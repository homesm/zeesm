//! Independent Spinel RCP emulator with virtual Zigbee 3.0 peers in radio range.
//!
//! This binary is the validation counterpart for a separately written host-side Zigbee stack.
//! HDLC-lite, Spinel, IEEE 802.15.4-2006 MAC framing, Zigbee PRO NWK/APS, ZDO, ZCL, AES-MMO,
//! HMAC-MMO and CCM* are implemented here on their own and share no code with that stack.
#[path = "fixtures/green_power.rs"]
mod green_power_fixture;
#[path = "fixtures/green_power_sink.rs"]
mod green_power_sink;
#[path = "fixtures/ota_reactive.rs"]
mod ota_fixture;
#[path = "fixtures/sleepy_ota.rs"]
mod sleepy_ota;
#[path = "fixtures/touchlink.rs"]
mod touchlink_fixture;
use aes::cipher::{BlockEncrypt, KeyInit};
use anyhow::{Context, Result, bail};
use ccm::AeadInPlace;
use clap::Parser;
use rand::{Rng, SeedableRng, rngs::StdRng};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::MissedTickBehavior;

// ---------------------------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------------------------

const SPINEL_CMD_RESET: u32 = 1;
const SPINEL_CMD_GET: u32 = 2;
const SPINEL_CMD_SET: u32 = 3;
const SPINEL_CMD_INSERT: u32 = 4;
const SPINEL_CMD_REMOVE: u32 = 5;
const SPINEL_CMD_IS: u32 = 6;
const SPINEL_CMD_INSERTED: u32 = 7;
const SPINEL_CMD_REMOVED: u32 = 8;

const PROP_LAST_STATUS: u32 = 0;
const PROP_PROTOCOL_VERSION: u32 = 1;
const PROP_NCP_VERSION: u32 = 2;
const PROP_CAPS: u32 = 5;
const PROP_HWADDR: u32 = 8;
const PROP_PHY_ENABLED: u32 = 0x20;
const PROP_PHY_CHAN: u32 = 0x21;
const PROP_PHY_TX_POWER: u32 = 0x25;
const PROP_MAC_SCAN_STATE: u32 = 0x30;
const PROP_MAC_SCAN_MASK: u32 = 0x31;
const PROP_MAC_SCAN_PERIOD: u32 = 0x32;
const PROP_MAC_ENERGY_SCAN_RESULT: u32 = 0x39;
const SCAN_STATE_IDLE: u8 = 0;
const SCAN_STATE_ENERGY: u8 = 2;
const PROP_MAC_LADDR: u32 = 0x34;
const PROP_MAC_SADDR: u32 = 0x35;
const PROP_MAC_PANID: u32 = 0x36;
const PROP_MAC_RAW_STREAM_ENABLED: u32 = 0x37;
const PROP_MAC_RX_ON_WHEN_IDLE_MODE: u32 = 0x3b;
const PROP_STREAM_RAW: u32 = 0x71;
const PROP_RCP_API_VERSION: u32 = 0xB0;
const PROP_SRC_MATCH_ENABLED: u32 = 0x1303;
const PROP_SRC_MATCH_SHORT: u32 = 0x1304;
const PROP_SRC_MATCH_EXT: u32 = 0x1305;

const STATUS_OK: u32 = 0;
const STATUS_INVALID_ARGUMENT: u32 = 3;
const STATUS_INVALID_STATE: u32 = 4;
const STATUS_PARSE_ERROR: u32 = 9;
const STATUS_NOMEM: u32 = 11;
const STATUS_PROP_NOT_FOUND: u32 = 13;
const STATUS_NO_ACK: u32 = 17;
const STATUS_INVALID_COMMAND_FOR_PROP: u32 = 21;
const STATUS_RESET_POWER_ON: u32 = 112;
const STATUS_RESET_SOFTWARE: u32 = 114;

/// Spinel capability numbers advertised by the emulator: WRITABLE_RAW_STREAM, 802.15.4-2006,
/// RCP_API_VERSION and MAC_RAW.
const CAPS: [u32; 4] = [8, 17, 64, 513];
const NCP_VERSION: &[u8] = b"zeesm-rcp-emulator/1\0";
const RCP_API_VERSION: u32 = 10;

const MAC_BEACON: u8 = 0;
const MAC_DATA: u8 = 1;
const MAC_CMD: u8 = 3;
const MAC_CMD_ASSOC_REQUEST: u8 = 0x01;
const MAC_CMD_ASSOC_RESPONSE: u8 = 0x02;
const MAC_CMD_DATA_REQUEST: u8 = 0x04;
const MAC_CMD_BEACON_REQUEST: u8 = 0x07;

const NWK_DATA: u8 = 0;
const NWK_CMD: u8 = 1;
const NWK_CMD_ROUTE_REQUEST: u8 = 0x01;
const NWK_CMD_ROUTE_REPLY: u8 = 0x02;
const NWK_CMD_NETWORK_STATUS: u8 = 0x03;
const NWK_STATUS_ADDRESS_CONFLICT: u8 = 0x0D;
const NWK_CMD_NETWORK_UPDATE: u8 = 0x0A;
const NWK_CMD_LEAVE: u8 = 0x04;
const NWK_CMD_ROUTE_RECORD: u8 = 0x05;
const NWK_CMD_LINK_STATUS: u8 = 0x08;
const NWK_CMD_REJOIN_REQUEST: u8 = 0x06;
const NWK_CMD_REJOIN_RESPONSE: u8 = 0x07;
const NWK_CMD_ED_TIMEOUT_REQUEST: u8 = 0x0B;
const NWK_CMD_ED_TIMEOUT_RESPONSE: u8 = 0x0C;
/// NWK security control: level 0 over the air, key identifier 1 (network key), extended nonce.
const NWK_SEC_CONTROL: u8 = 0x28;
const SEC_LEVEL_ENC_MIC_32: u8 = 5;

const APS_CMD_TRANSPORT_KEY: u8 = 0x05;
const APS_CMD_UPDATE_DEVICE: u8 = 0x06;
const APS_CMD_REMOVE_DEVICE: u8 = 0x07;
const APS_CMD_REQUEST_KEY: u8 = 0x08;
const APS_CMD_SWITCH_KEY: u8 = 0x09;
const APS_CMD_TUNNEL: u8 = 0x0E;
const APS_CMD_VERIFY_KEY: u8 = 0x0F;
const APS_CMD_CONFIRM_KEY: u8 = 0x10;
const KEY_TYPE_NETWORK: u8 = 0x01;
const KEY_TYPE_TC_LINK: u8 = 0x04;
/// The Basic Authorization Key of a Zigbee Direct Virtual Device.
const KEY_TYPE_BASIC_AUTHORIZATION: u8 = 0xB2;
/// Joiner Encapsulation and Device Capability Extension TLVs (Zigbee PRO 2023 Annex I); bit 0
/// of the capability marks a Zigbee Direct Virtual Device.
const TLV_JOINER_ENCAPSULATION: u8 = 72;
const TLV_DEVICE_CAPABILITY_EXTENSION: u8 = 76;
/// The virtual device a Zigbee Direct Device light serves (`--zigbee-direct`).
const VIRTUAL_DEVICE: u64 = 0x0012_4B00_5A5A_0D01;

const DEFAULT_TC_LINK_KEY: [u8; 16] = *b"ZigBeeAlliance09";

const HA_PROFILE: u16 = 0x0104;
/// Analog Value cluster and its writable description attribute.
const ANALOG_VALUE: u16 = 0x000E;
const DESCRIPTION: u16 = 0x001C;
/// OTA Upgrade cluster, an output (client) cluster of the first light with `--ota-client`.
const OTA: u16 = 0x0019;
/// Poll Control cluster: a sleepy device's Check-in, which the coordinator answers with a
/// Check-in Response.
const POLL_CONTROL: u16 = 0x0020;
/// Temperature Measurement cluster, whose measured value sleepy sensors report.
const TEMPERATURE_MEASUREMENT: u16 = 0x0402;
const COORDINATOR: u16 = 0x0000;

const TICK_MS: u64 = 10;
const SCAN_MS: u64 = 300;
const JOIN_RETRY_MS: u64 = 2_000;
const ASSOC_POLL_DELAY_MS: u64 = 200;
const ASSOC_POLLS: u8 = 5;
const KEY_WAIT_MS: u64 = 10_000;
const POLL_MS: u64 = 500;
const RX_WINDOW_MS: u64 = 300;
const LINK_KEY_TIMEOUT_MS: u64 = 5_000;
const LINK_KEY_TRIES: u8 = 3;

const HDLC_MAX_FRAME: usize = 2_048;
const SRC_MATCH_MAX: usize = 64;
const OUTBOX_MAX: usize = 32;
const RX_COUNTERS_MAX: usize = 32;
const APS_DEDUP_MAX: usize = 16;
const BINDINGS_MAX: usize = 16;
const GROUPS_MAX: usize = 16;
const SCENES_MAX: usize = 16;
const COUNTER_PERSIST_STEP: u32 = 256;
const COUNTER_RESTORE_GAP: u32 = 1_024;
const MAX_PEERS: usize = 64;
/// Children a virtual router accepts, and the broadcasts it remembers having relayed.
const CHILDREN_MAX: usize = 8;
const RELAYED_MAX: usize = 32;

// ---------------------------------------------------------------------------------------------
// Byte helpers
// ---------------------------------------------------------------------------------------------

fn le16(b: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?))
}

fn le32(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?))
}

fn le64(b: &[u8], i: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(i..i + 8)?.try_into().ok()?))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

fn unhex16(s: &str) -> Option<[u8; 16]> {
    if s.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

fn eui(v: u64) -> String {
    let b = v.to_be_bytes();
    b.iter()
        .map(|x| format!("{x:02x}"))
        .collect::<Vec<_>>()
        .join(":")
}

fn parse_eui64(s: &str) -> Result<u64, String> {
    let digits: String = s.chars().filter(|c| *c != ':' && *c != '-').collect();
    if digits.len() != 16 {
        return Err("EUI-64 needs 16 hex digits".into());
    }
    u64::from_str_radix(&digits, 16).map_err(|e| e.to_string())
}

/// A device that joins only with the link key derived from its install code.
#[derive(Clone, Debug)]
struct InstallCodeArg {
    ieee: u64,
    /// The install code followed by its CRC.
    code: Vec<u8>,
}

/// `EUI64:CODE`, the code in hexadecimal with its CRC.
fn parse_install_code(s: &str) -> Result<InstallCodeArg, String> {
    let (ieee, code) = s.rsplit_once(':').ok_or("expected EUI64:CODE")?;
    let ieee = parse_eui64(ieee)?;
    let code = (0..code.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(code.get(i..i + 2)?, 16).ok())
        .collect::<Option<Vec<u8>>>()
        .ok_or("install code needs hexadecimal digit pairs")?;
    let size = code.len().saturating_sub(2);
    if ![6, 8, 12, 16].contains(&size) || crc16_x25(&code[..size]).to_le_bytes() != code[size..] {
        return Err("install code length or CRC mismatch".into());
    }
    Ok(InstallCodeArg { ieee, code })
}

// ---------------------------------------------------------------------------------------------
// HDLC-lite and Spinel
// ---------------------------------------------------------------------------------------------

/// CRC-16/X.25: reflected polynomial 0x8408, initial value 0xFFFF, final XOR 0xFFFF.
fn crc16_x25(data: &[u8]) -> u16 {
    !crc16_reflected(0xFFFF, data)
}

/// IEEE 802.15.4 FCS (CRC-16/KERMIT): reflected polynomial 0x8408, initial value 0.
fn mac_fcs(data: &[u8]) -> u16 {
    crc16_reflected(0, data)
}

fn crc16_reflected(init: u16, data: &[u8]) -> u16 {
    let mut crc = init;
    for &b in data {
        crc ^= u16::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x8408
            } else {
                crc >> 1
            };
        }
    }
    crc
}

fn hdlc_needs_escape(b: u8) -> bool {
    matches!(b, 0x7E | 0x7D | 0x11 | 0x13 | 0xF8)
}

fn hdlc_encode(frame: &[u8]) -> Vec<u8> {
    let fcs = crc16_x25(frame).to_le_bytes();
    let mut out = Vec::with_capacity(frame.len() + 8);
    out.push(0x7E);
    for &b in frame.iter().chain(fcs.iter()) {
        if hdlc_needs_escape(b) {
            out.push(0x7D);
            out.push(b ^ 0x20);
        } else {
            out.push(b);
        }
    }
    out.push(0x7E);
    out
}

#[derive(Debug, PartialEq, Eq)]
enum Decoded {
    Nothing,
    Frame(Vec<u8>),
    Bad,
}

#[derive(Default)]
struct HdlcDecoder {
    buf: Vec<u8>,
    escape: bool,
    overflow: bool,
}

impl HdlcDecoder {
    fn push(&mut self, b: u8) -> Decoded {
        match b {
            0x7E => {
                let frame = std::mem::take(&mut self.buf);
                let broken = std::mem::take(&mut self.escape) | std::mem::take(&mut self.overflow);
                if frame.is_empty() && !broken {
                    return Decoded::Nothing;
                }
                if broken || frame.len() < 3 {
                    return Decoded::Bad;
                }
                let (body, fcs) = frame.split_at(frame.len() - 2);
                if crc16_x25(body).to_le_bytes() != fcs {
                    return Decoded::Bad;
                }
                Decoded::Frame(body.to_vec())
            }
            0x7D => {
                self.escape = true;
                Decoded::Nothing
            }
            _ => {
                let v = if std::mem::take(&mut self.escape) {
                    b ^ 0x20
                } else {
                    b
                };
                if self.buf.len() >= HDLC_MAX_FRAME {
                    self.overflow = true;
                } else {
                    self.buf.push(v);
                }
                Decoded::Nothing
            }
        }
    }
}

fn put_packed(out: &mut Vec<u8>, mut v: u32) {
    loop {
        let b = (v & 0x7F) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

fn get_packed(b: &[u8]) -> Option<(u32, usize)> {
    let mut v = 0u32;
    for (i, &x) in b.iter().enumerate().take(4) {
        v |= u32::from(x & 0x7F) << (7 * i);
        if x & 0x80 == 0 {
            return Some((v, i + 1));
        }
    }
    None
}

fn packed(v: u32) -> Vec<u8> {
    let mut out = Vec::new();
    put_packed(&mut out, v);
    out
}

fn spinel_frame(tid: u8, cmd: u32, prop: u32, value: &[u8]) -> Vec<u8> {
    let mut f = vec![0x80 | (tid & 0x0F)];
    put_packed(&mut f, cmd);
    put_packed(&mut f, prop);
    f.extend_from_slice(value);
    f
}

// ---------------------------------------------------------------------------------------------
// Security: AES-MMO, HMAC-MMO, CCM*
// ---------------------------------------------------------------------------------------------

type CcmStar = ccm::Ccm<aes::Aes128, ccm::consts::U4, ccm::consts::U13>;

fn aes_encrypt(key: &[u8; 16], block: &[u8; 16]) -> [u8; 16] {
    let cipher = aes::Aes128::new(key.into());
    let mut b = aes::Block::from(*block);
    cipher.encrypt_block(&mut b);
    b.into()
}

/// Zigbee Matyas-Meyer-Oseas hash over AES-128 for messages shorter than 2^16 bits.
fn mmo_hash(data: &[u8]) -> [u8; 16] {
    debug_assert!(data.len() < 8_192);
    let bits = (data.len() * 8) as u16;
    let mut m = data.to_vec();
    m.push(0x80);
    while m.len() % 16 != 14 {
        m.push(0);
    }
    m.extend_from_slice(&bits.to_be_bytes());
    let mut h = [0u8; 16];
    for block in m.as_chunks::<16>().0 {
        let e = aes_encrypt(&h, block);
        for ((o, x), y) in h.iter_mut().zip(e).zip(block) {
            *o = x ^ y;
        }
    }
    h
}

/// Keyed hash for message authentication with the MMO hash (block size 16 octets).
fn hmac_mmo(key: &[u8; 16], msg: &[u8]) -> [u8; 16] {
    let mut inner = key.map(|b| b ^ 0x36).to_vec();
    inner.extend_from_slice(msg);
    let inner_hash = mmo_hash(&inner);
    let mut outer = key.map(|b| b ^ 0x5C).to_vec();
    outer.extend_from_slice(&inner_hash);
    mmo_hash(&outer)
}

fn key_transport_key(link_key: &[u8; 16]) -> [u8; 16] {
    hmac_mmo(link_key, &[0x00])
}

fn key_load_key(link_key: &[u8; 16]) -> [u8; 16] {
    hmac_mmo(link_key, &[0x02])
}

/// Auxiliary security header shared by NWK and APS.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Aux {
    control: u8,
    counter: u32,
    src: Option<u64>,
    key_seq: Option<u8>,
}

impl Aux {
    fn key_id(&self) -> u8 {
        (self.control >> 3) & 3
    }

    fn parse(b: &[u8]) -> Option<(Aux, usize)> {
        let control = *b.first()?;
        let counter = le32(b, 1)?;
        let mut i = 5;
        let src = if control & 0x20 != 0 {
            i += 8;
            Some(le64(b, 5)?)
        } else {
            None
        };
        let key_seq = if (control >> 3) & 3 == 1 {
            let k = *b.get(i)?;
            i += 1;
            Some(k)
        } else {
            None
        };
        Some((
            Aux {
                control,
                counter,
                src,
                key_seq,
            },
            i,
        ))
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = vec![self.control];
        out.extend_from_slice(&self.counter.to_le_bytes());
        if let Some(s) = self.src {
            out.extend_from_slice(&s.to_le_bytes());
        }
        if let Some(k) = self.key_seq {
            out.push(k);
        }
        out
    }
}

fn ccm_nonce(src: u64, counter: u32, control: u8) -> [u8; 13] {
    let mut n = [0u8; 13];
    n[..8].copy_from_slice(&src.to_le_bytes());
    n[8..12].copy_from_slice(&counter.to_le_bytes());
    n[12] = control;
    n
}

/// Secures `payload` behind `header`: the nonce and authentication data use security level 5,
/// the transmitted auxiliary header carries level 0.
fn ccm_seal(header: &[u8], aux: &Aux, key: &[u8; 16], nonce_src: u64, payload: &[u8]) -> Vec<u8> {
    let mut aux5 = aux.clone();
    aux5.control = (aux.control & !7) | SEC_LEVEL_ENC_MIC_32;
    let mut frame = header.to_vec();
    let aux_off = frame.len();
    frame.extend(aux5.encode());
    let nonce = ccm_nonce(nonce_src, aux5.counter, aux5.control);
    let mut body = payload.to_vec();
    let cipher = CcmStar::new(key.into());
    let tag = cipher
        .encrypt_in_place_detached((&nonce).into(), &frame, &mut body)
        .expect("CCM* payload within limits");
    frame[aux_off] &= !7;
    frame.extend(body);
    frame.extend_from_slice(&tag);
    frame
}

/// Opens a frame whose auxiliary header starts at `aux_off`; returns the header and plaintext.
fn ccm_open(
    frame: &[u8],
    aux_off: usize,
    key: &[u8; 16],
    fallback_src: Option<u64>,
) -> Option<(Aux, Vec<u8>)> {
    let (aux, aux_len) = Aux::parse(frame.get(aux_off..)?)?;
    let body_off = aux_off + aux_len;
    if frame.len() < body_off + 4 {
        return None;
    }
    let mut aad = frame[..body_off].to_vec();
    aad[aux_off] = (aad[aux_off] & !7) | SEC_LEVEL_ENC_MIC_32;
    let src = aux.src.or(fallback_src)?;
    let nonce = ccm_nonce(src, aux.counter, aad[aux_off]);
    let (ct, tag) = frame[body_off..].split_at(frame.len() - body_off - 4);
    let mut body = ct.to_vec();
    let cipher = CcmStar::new(key.into());
    cipher
        .decrypt_in_place_detached((&nonce).into(), &aad, &mut body, tag.into())
        .ok()?;
    Some((aux, body))
}

// ---------------------------------------------------------------------------------------------
// IEEE 802.15.4 MAC
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MacAddr {
    None,
    Short(u16),
    Ext(u64),
}

impl MacAddr {
    fn mode(self) -> u16 {
        match self {
            MacAddr::None => 0,
            MacAddr::Short(_) => 2,
            MacAddr::Ext(_) => 3,
        }
    }

    fn write(self, out: &mut Vec<u8>) {
        match self {
            MacAddr::None => {}
            MacAddr::Short(s) => out.extend_from_slice(&s.to_le_bytes()),
            MacAddr::Ext(e) => out.extend_from_slice(&e.to_le_bytes()),
        }
    }

    fn read(mode: u16, b: &[u8], i: &mut usize) -> Option<MacAddr> {
        match mode {
            0 => Some(MacAddr::None),
            2 => {
                let v = le16(b, *i)?;
                *i += 2;
                Some(MacAddr::Short(v))
            }
            3 => {
                let v = le64(b, *i)?;
                *i += 8;
                Some(MacAddr::Ext(v))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct MacFrame {
    ftype: u8,
    security: bool,
    pending: bool,
    ack_req: bool,
    pan_comp: bool,
    seq: u8,
    dst_pan: Option<u16>,
    dst: MacAddr,
    src_pan: Option<u16>,
    src: MacAddr,
    payload: Vec<u8>,
}

impl MacFrame {
    fn new(ftype: u8, dst_pan: u16, dst: MacAddr, src: MacAddr, payload: Vec<u8>) -> Self {
        let unicast = !matches!(dst, MacAddr::None | MacAddr::Short(0xFFFF));
        MacFrame {
            ftype,
            security: false,
            pending: false,
            ack_req: unicast,
            pan_comp: dst != MacAddr::None && src != MacAddr::None,
            seq: 0,
            dst_pan: (dst != MacAddr::None).then_some(dst_pan),
            dst,
            src_pan: None,
            src,
            payload,
        }
    }

    fn is_broadcast(&self) -> bool {
        matches!(self.dst, MacAddr::None | MacAddr::Short(0xFFFF))
    }

    fn command(&self) -> Option<u8> {
        (self.ftype == MAC_CMD).then(|| self.payload.first().copied())?
    }

    fn encode(&self) -> Vec<u8> {
        let fc: u16 = u16::from(self.ftype & 7)
            | u16::from(self.security) << 3
            | u16::from(self.pending) << 4
            | u16::from(self.ack_req) << 5
            | u16::from(self.pan_comp) << 6
            | self.dst.mode() << 10
            | self.src.mode() << 14;
        let mut out = fc.to_le_bytes().to_vec();
        out.push(self.seq);
        if self.dst != MacAddr::None {
            out.extend_from_slice(&self.dst_pan.unwrap_or(0xFFFF).to_le_bytes());
            self.dst.write(&mut out);
        }
        if self.src != MacAddr::None {
            if !(self.pan_comp && self.dst != MacAddr::None) {
                let pan = self.src_pan.or(self.dst_pan).unwrap_or(0xFFFF);
                out.extend_from_slice(&pan.to_le_bytes());
            }
            self.src.write(&mut out);
        }
        out.extend_from_slice(&self.payload);
        out
    }

    fn parse(b: &[u8]) -> Option<MacFrame> {
        let fc = le16(b, 0)?;
        let seq = *b.get(2)?;
        let ftype = (fc & 7) as u8;
        if (fc >> 12) & 3 > 1 {
            return None;
        }
        let pan_comp = fc & 0x40 != 0;
        let mut i = 3;
        let dst_mode = (fc >> 10) & 3;
        let src_mode = (fc >> 14) & 3;
        let dst_pan = if dst_mode != 0 {
            let p = le16(b, i)?;
            i += 2;
            Some(p)
        } else {
            None
        };
        let dst = MacAddr::read(dst_mode, b, &mut i)?;
        let src_pan = if src_mode != 0 {
            if pan_comp && dst_pan.is_some() {
                dst_pan
            } else {
                let p = le16(b, i)?;
                i += 2;
                Some(p)
            }
        } else {
            None
        };
        let src = MacAddr::read(src_mode, b, &mut i)?;
        Some(MacFrame {
            ftype,
            security: fc & 0x08 != 0,
            pending: fc & 0x10 != 0,
            ack_req: fc & 0x20 != 0,
            pan_comp,
            seq,
            dst_pan,
            dst,
            src_pan,
            src,
            payload: b.get(i..)?.to_vec(),
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Zigbee NWK and APS headers
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
struct NwkHeader {
    fc: u16,
    dst: u16,
    src: u16,
    radius: u8,
    seq: u8,
    dst_ieee: Option<u64>,
    src_ieee: Option<u64>,
    /// Parsed source route subframe (relay index, relays nearest the destination first); not
    /// re-encoded, as the emulated relays are always the last hop.
    source_route: Option<(u8, Vec<u16>)>,
}

impl NwkHeader {
    fn frame_type(&self) -> u8 {
        (self.fc & 3) as u8
    }

    fn secured(&self) -> bool {
        self.fc & 0x0200 != 0
    }

    fn parse(b: &[u8]) -> Option<(NwkHeader, usize)> {
        let fc = le16(b, 0)?;
        if (fc >> 2) & 0x0F != 2 {
            return None;
        }
        let dst = le16(b, 2)?;
        let src = le16(b, 4)?;
        let radius = *b.get(6)?;
        let seq = *b.get(7)?;
        let mut i = 8;
        let dst_ieee = if fc & 0x0800 != 0 {
            i += 8;
            Some(le64(b, i - 8)?)
        } else {
            None
        };
        let src_ieee = if fc & 0x1000 != 0 {
            i += 8;
            Some(le64(b, i - 8)?)
        } else {
            None
        };
        if fc & 0x0100 != 0 {
            i += 1;
        }
        let mut source_route = None;
        if fc & 0x0400 != 0 {
            let relays = usize::from(*b.get(i)?);
            let index = *b.get(i + 1)?;
            let list = b
                .get(i + 2..i + 2 + 2 * relays)?
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            source_route = Some((index, list));
            i += 2 + 2 * relays;
        }
        if b.len() < i {
            return None;
        }
        Some((
            NwkHeader {
                fc,
                dst,
                src,
                radius,
                seq,
                dst_ieee,
                src_ieee,
                source_route,
            },
            i,
        ))
    }

    fn encode(&self) -> Vec<u8> {
        let mut fc = self.fc & !0x1D00;
        if self.dst_ieee.is_some() {
            fc |= 0x0800;
        }
        if self.src_ieee.is_some() {
            fc |= 0x1000;
        }
        let mut out = fc.to_le_bytes().to_vec();
        out.extend_from_slice(&self.dst.to_le_bytes());
        out.extend_from_slice(&self.src.to_le_bytes());
        out.push(self.radius);
        out.push(self.seq);
        if let Some(d) = self.dst_ieee {
            out.extend_from_slice(&d.to_le_bytes());
        }
        if let Some(s) = self.src_ieee {
            out.extend_from_slice(&s.to_le_bytes());
        }
        out
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ApsHeader {
    fc: u8,
    dst_ep: Option<u8>,
    group: Option<u16>,
    cluster: u16,
    profile: u16,
    src_ep: u8,
    counter: u8,
    /// Fragmented transfer: fragmentation field (1 first block, 2 later block), block number
    /// (the block count in a first block) and, in an acknowledgement, the acknowledged blocks.
    fragment: Option<(u8, u8, Option<u8>)>,
}

impl ApsHeader {
    fn frame_type(&self) -> u8 {
        self.fc & 3
    }

    fn delivery(&self) -> u8 {
        (self.fc >> 2) & 3
    }

    fn secured(&self) -> bool {
        self.fc & 0x20 != 0
    }

    fn ack_req(&self) -> bool {
        self.fc & 0x40 != 0
    }

    fn parse(b: &[u8]) -> Option<(ApsHeader, usize)> {
        let fc = *b.first()?;
        let ftype = fc & 3;
        let delivery = (fc >> 2) & 3;
        let mut i = 1;
        let mut h = ApsHeader {
            fc,
            dst_ep: None,
            group: None,
            cluster: 0,
            profile: 0,
            src_ep: 0,
            counter: 0,
            fragment: None,
        };
        let addressed = ftype == 0 || (ftype == 2 && fc & 0x10 == 0);
        if addressed {
            if delivery == 3 {
                h.group = Some(le16(b, i)?);
                i += 2;
            } else {
                h.dst_ep = Some(*b.get(i)?);
                i += 1;
            }
            h.cluster = le16(b, i)?;
            h.profile = le16(b, i + 2)?;
            h.src_ep = *b.get(i + 4)?;
            i += 5;
        }
        h.counter = *b.get(i)?;
        i += 1;
        if fc & 0x80 != 0 {
            let fragmentation = *b.get(i)? & 3;
            i += 1;
            match fragmentation {
                0 => {}
                1 | 2 => {
                    let block = *b.get(i)?;
                    i += 1;
                    let acknowledged = if ftype == 2 {
                        i += 1;
                        Some(*b.get(i - 1)?)
                    } else {
                        None
                    };
                    h.fragment = Some((fragmentation, block, acknowledged));
                }
                _ => return None,
            }
        }
        Some((h, i))
    }
}

/// Blocks of a fragmented transfer a light receives at once, and one it sends.
const FRAGMENTS_IN_MAX: usize = 4;
/// APS payload one frame carries from a peer: 127-byte PSDU minus FCS, MAC header, NWK header
/// with the source IEEE address, NWK security and the APS data header.
const APS_ROOM: usize = 125 - 9 - 16 - 18 - 8;
const FRAGMENT_ACK_WAIT_MS: u64 = 1_600;
const FRAGMENT_RETRIES: u8 = 3;

/// A fragmented transfer a peer receives: its blocks so far.
struct Reassembly {
    src: u16,
    counter: u8,
    header: ApsHeader,
    blocks: Vec<Option<Vec<u8>>>,
    expires: u64,
}
/// A fragmented transfer a peer sends: the block it waits to have acknowledged.
struct Fragmenting {
    out: ApsOut,
    counter: u8,
    payload: Vec<u8>,
    blocks: u8,
    next: u8,
    retries: u8,
    deadline: u64,
}

/// Coordinator-side helper also used by the unit tests: builds an APS command header.
fn aps_command_header(secured: bool, counter: u8) -> Vec<u8> {
    vec![0x01 | if secured { 0x20 } else { 0 }, counter]
}

// ---------------------------------------------------------------------------------------------
// RCP state and the radio medium
// ---------------------------------------------------------------------------------------------

struct Rcp {
    hwaddr: u64,
    laddr: u64,
    saddr: u16,
    panid: u16,
    chan: u8,
    tx_power: i8,
    phy_enabled: bool,
    raw_enabled: bool,
    /// Whether the receiver stays on between transmissions; off, the radio hears nothing.
    rx_on_when_idle: bool,
    src_match_enabled: bool,
    src_short: Vec<u16>,
    src_ext: Vec<u64>,
    /// Channels an energy scan request names; an OpenThread RCP takes exactly one.
    scan_mask: Vec<u8>,
    /// Milliseconds an energy scan samples its channel.
    scan_period: u16,
    /// The channel being measured and when its result is reported. The radio is off the
    /// network's channel meanwhile: it neither receives nor transmits.
    scanning: Option<(u8, u64)>,
}

impl Rcp {
    fn new(hwaddr: u64) -> Self {
        Rcp {
            hwaddr,
            laddr: hwaddr,
            saddr: 0xFFFE,
            panid: 0xFFFF,
            chan: 11,
            tx_power: 0,
            phy_enabled: false,
            raw_enabled: false,
            rx_on_when_idle: true,
            src_match_enabled: false,
            src_short: Vec::new(),
            src_ext: Vec::new(),
            scan_mask: Vec::new(),
            scan_period: 0,
            scanning: None,
        }
    }

    fn get(&self, prop: u32) -> Option<Vec<u8>> {
        Some(match prop {
            PROP_LAST_STATUS => packed(STATUS_OK),
            PROP_PROTOCOL_VERSION => {
                let mut v = packed(4);
                put_packed(&mut v, 3);
                v
            }
            PROP_NCP_VERSION => NCP_VERSION.to_vec(),
            PROP_CAPS => {
                let mut v = Vec::new();
                for c in CAPS {
                    put_packed(&mut v, c);
                }
                v
            }
            PROP_HWADDR => self.hwaddr.to_be_bytes().to_vec(),
            PROP_PHY_ENABLED => vec![u8::from(self.phy_enabled)],
            PROP_PHY_CHAN => vec![self.chan],
            PROP_PHY_TX_POWER => vec![self.tx_power as u8],
            PROP_MAC_LADDR => self.laddr.to_be_bytes().to_vec(),
            PROP_MAC_SADDR => self.saddr.to_le_bytes().to_vec(),
            PROP_MAC_PANID => self.panid.to_le_bytes().to_vec(),
            PROP_MAC_RAW_STREAM_ENABLED => vec![u8::from(self.raw_enabled)],
            PROP_MAC_RX_ON_WHEN_IDLE_MODE => vec![u8::from(self.rx_on_when_idle)],
            PROP_SRC_MATCH_ENABLED => vec![u8::from(self.src_match_enabled)],
            PROP_SRC_MATCH_SHORT => self
                .src_short
                .iter()
                .flat_map(|s| s.to_le_bytes())
                .collect(),
            PROP_SRC_MATCH_EXT => self.src_ext.iter().flat_map(|e| e.to_be_bytes()).collect(),
            PROP_RCP_API_VERSION => packed(RCP_API_VERSION),
            PROP_MAC_SCAN_STATE => vec![if self.scanning.is_some() {
                SCAN_STATE_ENERGY
            } else {
                SCAN_STATE_IDLE
            }],
            PROP_MAC_SCAN_MASK => self.scan_mask.clone(),
            PROP_MAC_SCAN_PERIOD => self.scan_period.to_le_bytes().to_vec(),
            _ => return None,
        })
    }
    /// Start or stop an energy scan, as OpenThread RCP firmware takes it: the radio must be
    /// enabled, the mask must name one channel and no scan may be running.
    fn scan_state(&mut self, v: &[u8], now: u64) -> Result<(), u32> {
        match v {
            [SCAN_STATE_ENERGY] => {
                if !self.phy_enabled || self.scanning.is_some() {
                    return Err(STATUS_INVALID_STATE);
                }
                let [channel] = self.scan_mask[..] else {
                    return Err(STATUS_INVALID_ARGUMENT);
                };
                self.scanning = Some((channel, now + u64::from(self.scan_period)));
                Ok(())
            }
            [SCAN_STATE_IDLE] => {
                self.scanning = None;
                Ok(())
            }
            [_] => Err(STATUS_INVALID_ARGUMENT),
            _ => Err(STATUS_PARSE_ERROR),
        }
    }

    /// Applies a property write; `Err` carries the Spinel status to report.
    fn set(&mut self, prop: u32, v: &[u8]) -> Result<(), u32> {
        let byte = || v.first().copied().ok_or(STATUS_PARSE_ERROR);
        // Like OpenThread RCP firmware, the radio must be enabled before its addresses,
        // PAN, channel and source-match tables are written.
        if !self.phy_enabled
            && matches!(
                prop,
                PROP_PHY_CHAN
                    | PROP_MAC_LADDR
                    | PROP_MAC_SADDR
                    | PROP_MAC_PANID
                    | PROP_SRC_MATCH_ENABLED
                    | PROP_SRC_MATCH_SHORT
                    | PROP_SRC_MATCH_EXT
            )
        {
            return Err(STATUS_INVALID_STATE);
        }
        match prop {
            PROP_PHY_ENABLED => self.phy_enabled = byte()? != 0,
            PROP_PHY_CHAN => {
                let c = byte()?;
                if !(11..=26).contains(&c) {
                    return Err(STATUS_INVALID_ARGUMENT);
                }
                self.chan = c;
            }
            PROP_PHY_TX_POWER => self.tx_power = byte()? as i8,
            PROP_MAC_LADDR => {
                self.laddr = u64::from_be_bytes(
                    v.get(..8)
                        .ok_or(STATUS_PARSE_ERROR)?
                        .try_into()
                        .map_err(|_| STATUS_PARSE_ERROR)?,
                );
            }
            PROP_MAC_SADDR => self.saddr = le16(v, 0).ok_or(STATUS_PARSE_ERROR)?,
            PROP_MAC_PANID => self.panid = le16(v, 0).ok_or(STATUS_PARSE_ERROR)?,
            PROP_MAC_RAW_STREAM_ENABLED => self.raw_enabled = byte()? != 0,
            PROP_MAC_RX_ON_WHEN_IDLE_MODE => self.rx_on_when_idle = byte()? != 0,
            PROP_SRC_MATCH_ENABLED => self.src_match_enabled = byte()? != 0,
            PROP_SRC_MATCH_SHORT => {
                if !v.len().is_multiple_of(2) {
                    return Err(STATUS_PARSE_ERROR);
                }
                if v.len() / 2 > SRC_MATCH_MAX {
                    return Err(STATUS_NOMEM);
                }
                self.src_short = v
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
            }
            PROP_SRC_MATCH_EXT => {
                if !v.len().is_multiple_of(8) {
                    return Err(STATUS_PARSE_ERROR);
                }
                if v.len() / 8 > SRC_MATCH_MAX {
                    return Err(STATUS_NOMEM);
                }
                // EUI-64s travel most significant byte first, as for LADDR and HWADDR.
                self.src_ext = v
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .map(|c| u64::from_be_bytes(*c))
                    .collect();
            }
            PROP_MAC_SCAN_MASK => {
                if v.is_empty() || v.iter().any(|c| !(11..=26).contains(c)) {
                    return Err(STATUS_INVALID_ARGUMENT);
                }
                self.scan_mask = v.to_vec();
            }
            PROP_MAC_SCAN_PERIOD => {
                let period = le16(v, 0).ok_or(STATUS_PARSE_ERROR)?;
                if period == 0 {
                    return Err(STATUS_INVALID_ARGUMENT);
                }
                self.scan_period = period;
            }
            PROP_LAST_STATUS
            | PROP_PROTOCOL_VERSION
            | PROP_NCP_VERSION
            | PROP_CAPS
            | PROP_HWADDR
            | PROP_RCP_API_VERSION => return Err(STATUS_INVALID_COMMAND_FOR_PROP),
            _ => return Err(STATUS_PROP_NOT_FOUND),
        }
        Ok(())
    }

    fn insert_remove(&mut self, prop: u32, v: &[u8], insert: bool) -> Result<(), u32> {
        match prop {
            PROP_SRC_MATCH_SHORT => {
                if v.len() != 2 {
                    return Err(STATUS_PARSE_ERROR);
                }
                let s = u16::from_le_bytes([v[0], v[1]]);
                if insert {
                    if !self.src_short.contains(&s) {
                        if self.src_short.len() >= SRC_MATCH_MAX {
                            return Err(STATUS_NOMEM);
                        }
                        self.src_short.push(s);
                    }
                } else {
                    self.src_short.retain(|x| *x != s);
                }
            }
            PROP_SRC_MATCH_EXT => {
                let e = u64::from_be_bytes(v.try_into().map_err(|_| STATUS_PARSE_ERROR)?);
                if insert {
                    if !self.src_ext.contains(&e) {
                        if self.src_ext.len() >= SRC_MATCH_MAX {
                            return Err(STATUS_NOMEM);
                        }
                        self.src_ext.push(e);
                    }
                } else {
                    self.src_ext.retain(|x| *x != e);
                }
            }
            p if self.get(p).is_some() || p == PROP_STREAM_RAW => {
                return Err(STATUS_INVALID_COMMAND_FOR_PROP);
            }
            _ => return Err(STATUS_PROP_NOT_FOUND),
        }
        Ok(())
    }

    /// Receive path for a frame a peer put on the air, filtered as an OpenThread RCP's radio
    /// filters it: only while the radio is enabled with its raw stream on and its receiver on
    /// when idle, on the channel it was moved to and not scanning. A frame with a destination
    /// passes only when it names this PAN or the broadcast PAN and this radio's short or
    /// extended address or the broadcast address, so a beacon request (broadcast PAN and
    /// address) passes whatever PAN the radio holds. Returns (acknowledged, frame pending).
    fn receive(&self, out: &mut Vec<Vec<u8>>, psdu: &[u8], channel: u8, now: u64) -> (bool, bool) {
        if !self.phy_enabled
            || !self.raw_enabled
            || !self.rx_on_when_idle
            || channel != self.chan
            || self.scanning.is_some()
        {
            return (false, false);
        }
        let Some(f) = MacFrame::parse(psdu) else {
            return (false, false);
        };
        let pan_ok = matches!(f.dst_pan, Some(p) if p == self.panid || p == 0xFFFF);
        let accept = match f.dst {
            MacAddr::None => true,
            MacAddr::Short(s) => pan_ok && (s == 0xFFFF || s == self.saddr),
            MacAddr::Ext(e) => pan_ok && e == self.laddr,
        };
        if !accept {
            return (false, false);
        }
        out.push(stream_raw_indication(psdu, channel, now));
        let acked = f.ack_req && !f.is_broadcast();
        let pending = acked
            && f.command() == Some(MAC_CMD_DATA_REQUEST)
            && (!self.src_match_enabled
                || match f.src {
                    MacAddr::Short(s) => self.src_short.contains(&s),
                    MacAddr::Ext(e) => self.src_ext.contains(&e),
                    MacAddr::None => false,
                });
        (acked, pending)
    }
}

fn stream_raw_indication(psdu: &[u8], channel: u8, now: u64) -> Vec<u8> {
    let mut v = Vec::with_capacity(psdu.len() + 24);
    v.extend_from_slice(&((psdu.len() + 2) as u16).to_le_bytes());
    v.extend_from_slice(psdu);
    v.extend_from_slice(&mac_fcs(psdu).to_le_bytes());
    v.push((-50i8) as u8);
    v.push((-100i8) as u8);
    v.extend_from_slice(&0u16.to_le_bytes());
    v.extend_from_slice(&10u16.to_le_bytes());
    v.push(channel);
    v.push(200);
    v.extend_from_slice(&now.saturating_mul(1_000).to_le_bytes());
    spinel_frame(0, SPINEL_CMD_IS, PROP_STREAM_RAW, &v)
}

struct World {
    rcp: Rcp,
    peers: Vec<Peer>,
    /// Spinel frames waiting for the host (unencoded).
    out: Vec<Vec<u8>>,
    /// The strongest signal an energy scan hears on each channel 11-26, in dBm.
    energy: [i8; 16],
    /// Scripted events a test starts by creating their cue file in this directory, played
    /// once every device joined; each cue file is removed when its event plays.
    cues: Option<PathBuf>,
    /// The cues not yet played.
    pending_cues: Vec<Cue>,
    /// A Touchlink light waiting on its own channel for Inter-PAN frames.
    touchlink: Option<TouchlinkTarget>,
    /// The remote Green Power sink on the first light, and its GPDs.
    sink: Option<RemoteSink>,
}

/// A Green Power sink on an emulated router (fixtures/green_power_sink.rs) whose GPDs only
/// the coordinator hears: the coordinator, as the router's proxy, forwards their frames. The
/// `gp-sink-*` cues make the sink pair and remove GPDs, open commissioning and read the
/// coordinator's Proxy Table, and make the GPDs send.
struct RemoteSink {
    /// The light that is the sink.
    peer: usize,
    /// How often the `gp-sink-press` cue played.
    presses: u32,
    /// What happens next, and when.
    steps: VecDeque<(u64, SinkStep)>,
}
enum SinkStep {
    /// A GPDF that only the coordinator hears.
    Gpdf(green_power_sink::Gpdf),
    /// A Green Power cluster frame the sink sends the coordinator, or broadcasts.
    Send { zcl: Vec<u8>, broadcast: bool },
}

/// A Touchlink light (fixtures/touchlink.rs): it hears the host's Inter-PAN frames sent on
/// its channel, acknowledges unicasts to it there and answers scans after a short delay. The
/// light's audit file also records each channel the host moves the radio to once the radio
/// carries frames (`channel N`), and refused moves.
struct TouchlinkTarget {
    light: touchlink_fixture::Target,
    /// Refuse moving the radio to channel 20, as firmware refusing a channel would.
    refuse_20: bool,
    /// Answers on their way: when, on which channel, and the MAC frame.
    replies: VecDeque<(u64, u8, Vec<u8>)>,
}
/// How long a Touchlink light takes to answer a scan request.
const TOUCHLINK_REPLY_MS: u64 = 20;

/// A scripted event of the emulated network, started by its cue file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cue {
    /// The first light takes the first sensor's address and announces it.
    AddressConflict,
    /// A beacon of another network using the host's PAN identifier is heard.
    ForeignPan,
    /// Sleepy sensors go silent for `ms` milliseconds: no polls, reports or reception.
    SensorOutage { ms: u64 },
    /// The first light announces itself again, as after a power cycle.
    Announce,
    /// The first light is reset to its factory state without telling the network: it forgets
    /// the network, its groups, bindings, scenes and reporting, and joins again as a new
    /// device while the network permits joining.
    Reset,
    /// The remote sink pairs its switch (lightweight unicast, unicast to the coordinator) and
    /// toggle switch (derived groupcast, broadcast), and asks for full unicast.
    GreenPowerPair,
    /// The remote sink's GPDs send: the first time also a repeated frame, a wrong MIC and a
    /// duplicate; later a replay and new frames. It plays each time its cue file appears.
    GreenPowerPress,
    /// The remote sink holds the coordinator in commissioning mode, a new GPD commissions,
    /// the sink pairs it, the GPD's commissioning frame comes once more, and the toggle
    /// switch sends.
    GreenPowerCommission,
    /// The remote sink reads the coordinator's Proxy Table.
    GreenPowerTable,
    /// The remote sink removes its switch, which then sends once more, as does the toggle
    /// switch.
    GreenPowerRemove,
    /// The Zigbee Direct Device light reports its virtual device's join.
    VirtualDeviceJoin,
    /// The reply-flood sensor checks in and then sends its burst of temperature reports.
    ReplyFlood,
}

impl Cue {
    fn file(self) -> &'static str {
        match self {
            Cue::AddressConflict => "address-conflict",
            Cue::ForeignPan => "foreign-pan",
            Cue::SensorOutage { .. } => "sensor-outage",
            Cue::Announce => "announce",
            Cue::Reset => "reset",
            Cue::GreenPowerPair => "gp-sink-pair",
            Cue::GreenPowerPress => "gp-sink-press",
            Cue::GreenPowerCommission => "gp-sink-commission",
            Cue::GreenPowerTable => "gp-sink-table",
            Cue::GreenPowerRemove => "gp-sink-remove",
            Cue::VirtualDeviceJoin => "zvd-join",
            Cue::ReplyFlood => "reply-flood",
        }
    }
}

/// What an energy scan hears on a channel nobody configured: a quiet 2.4 GHz channel.
const QUIET_DBM: i8 = -96;
/// The extended PAN ID of the foreign network whose beacon the `foreign-pan` cue plays.
const FOREIGN_EXTENDED_PAN_ID: u64 = 0x00FE_ED00_0000_0001;

impl World {
    fn new(hwaddr: u64, peers: Vec<Peer>) -> Self {
        World {
            rcp: Rcp::new(hwaddr),
            peers,
            out: Vec::new(),
            energy: [QUIET_DBM; 16],
            cues: None,
            pending_cues: Vec::new(),
            touchlink: None,
            sink: None,
        }
    }
    /// The host moves the radio while the Touchlink light listens: recorded, and refused for
    /// channel 20 in that mode. `None` leaves the write to the ordinary path.
    fn touchlink_channel(&mut self, tid: u8, value: &[u8]) -> Option<()> {
        let target = self.touchlink.as_mut()?;
        if !self.rcp.raw_enabled {
            return None;
        }
        let &[channel] = value else {
            return None;
        };
        if target.refuse_20 && channel == 20 {
            if let Err(e) = target.light.record("refused channel 20") {
                eprintln!("rcp: Touchlink audit: {e:#}");
            }
            self.last_status(tid, STATUS_INVALID_ARGUMENT);
            return Some(());
        }
        if let Err(e) = target.light.record(&format!("channel {channel}")) {
            eprintln!("rcp: Touchlink audit: {e:#}");
        }
        None
    }
    /// A host transmission that is an Inter-PAN frame (destination PAN 0xFFFF, stub NWK
    /// header): the Touchlink light takes it when one listens. Returns whether it was
    /// acknowledged, or `None` for any other frame.
    fn touchlink_frame(&mut self, psdu: &[u8], channel: u8, now: u64) -> Option<bool> {
        let frame = MacFrame::parse(psdu)?;
        if frame.dst_pan != Some(0xFFFF) || frame.payload.get(..2) != Some(&[0x0b, 0x00][..]) {
            return None;
        }
        let Some(target) = self.touchlink.as_mut() else {
            eprintln!("rcp: Inter-PAN frame with nobody listening");
            return Some(false);
        };
        let (to, zcl) = match touchlink_fixture::mac_request(psdu, self.rcp.laddr, self.rcp.panid) {
            Ok(request) => request,
            Err(e) => {
                eprintln!("rcp: invalid Inter-PAN frame: {e:#}");
                return Some(false);
            }
        };
        match target.light.receive(channel, to, &zcl) {
            Ok(Some(answer)) => target.replies.push_back((
                now + TOUCHLINK_REPLY_MS,
                channel,
                touchlink_fixture::mac_reply(self.rcp.laddr, &answer),
            )),
            Ok(None) => {}
            Err(e) => eprintln!("rcp: Touchlink frame refused: {e:#}"),
        }
        // The light acknowledges only unicasts to it on its own channel.
        Some(
            to == touchlink_fixture::To::Ieee(touchlink_fixture::IEEE)
                && channel == target.light.channel
                && !target.light.silent,
        )
    }
    /// Play the scripted events whose cue file appeared, once every device joined and the
    /// host's radio is up: each plays once and its cue file is removed.
    fn script(&mut self, now: u64) {
        let Some(directory) = &self.cues else {
            return;
        };
        if self.pending_cues.is_empty()
            || !self.rcp.raw_enabled
            || !self.peers.iter().all(|p| p.join == Join::Joined)
        {
            return;
        }
        let mut cued = vec![];
        for cue in &self.pending_cues {
            let path = directory.join(cue.file());
            if path.exists() {
                if let Err(e) = std::fs::remove_file(&path) {
                    panic!("remove cue {}: {e}", path.display());
                }
                cued.push(*cue);
            }
        }
        self.pending_cues.retain(|c| !cued.contains(c));
        // The GPDs send again whenever their cue appears again.
        if cued.contains(&Cue::GreenPowerPress) {
            self.pending_cues.push(Cue::GreenPowerPress);
        }
        for cue in cued {
            eprintln!("rcp: cue {}", cue.file());
            match cue {
                Cue::AddressConflict => self.address_conflict(now),
                Cue::ForeignPan => self.foreign_beacon(now),
                Cue::SensorOutage { ms } => {
                    for peer in self.peers.iter_mut().filter(|p| p.kind == Kind::Sensor) {
                        peer.go_silent(now, ms);
                    }
                }
                Cue::Announce => {
                    if let Some(light) = self.peers.iter_mut().find(|p| p.kind == Kind::Light) {
                        light.log("announces itself again");
                        light.announce(now);
                    }
                }
                Cue::Reset => {
                    if let Some(light) = self.peers.iter_mut().find(|p| p.kind == Kind::Light) {
                        light.factory_reset(now);
                    }
                }
                Cue::GreenPowerPair
                | Cue::GreenPowerPress
                | Cue::GreenPowerCommission
                | Cue::GreenPowerTable
                | Cue::GreenPowerRemove => self.green_power_sink(cue, now),
                Cue::VirtualDeviceJoin => {
                    if let Some(light) = self.peers.iter_mut().find(|p| p.virtual_device.is_some())
                    {
                        light.virtual_device_join(now);
                    }
                }
                Cue::ReplyFlood => {
                    if let Some(sensor) = self.peers.iter_mut().find(|p| p.reply_flood) {
                        sensor.start_reply_flood(now);
                    }
                }
            }
        }
    }
    /// Plan what the remote sink and its GPDs do for `cue`.
    fn green_power_sink(&mut self, cue: Cue, now: u64) {
        use green_power_sink as gp;
        let Some(sink) = &self.sink else {
            return;
        };
        let (index, presses) = (sink.peer, sink.presses);
        let Some(short) = self.peers[index].short() else {
            return;
        };
        let ieee = self.peers[index].ieee;
        let send = |zcl: Vec<u8>, broadcast: bool| SinkStep::Send { zcl, broadcast };
        let steps = match cue {
            Cue::GreenPowerPair => {
                // Derived groupcast reaches the sink through its membership of the alias group.
                let group = gp::alias(gp::TOGGLE);
                if !self.peers[index].groups.contains(&group) {
                    self.peers[index].groups.push(group);
                }
                vec![
                    (0, send(gp::pair_switch(ieee, short), false)),
                    (0, send(gp::pair_toggle(), true)),
                    (0, send(gp::pair_full_unicast(ieee, short), false)),
                ]
            }
            Cue::GreenPowerPress if presses == 0 => vec![
                (
                    0,
                    SinkStep::Gpdf(gp::press(gp::PAIRED_COUNTER + 1, 0x20, true)),
                ),
                // The same frame again: no longer fresh.
                (
                    10,
                    SinkStep::Gpdf(gp::press(gp::PAIRED_COUNTER + 1, 0x20, true)),
                ),
                (
                    20,
                    SinkStep::Gpdf(gp::press(gp::PAIRED_COUNTER + 2, 0x21, false)),
                ),
                (30, SinkStep::Gpdf(gp::toggle(0x41))),
                // The same MAC sequence number within gpDuplicateTimeout.
                (40, SinkStep::Gpdf(gp::toggle(0x41))),
                (50, SinkStep::Gpdf(gp::toggle(0x42))),
            ],
            Cue::GreenPowerPress => vec![
                // A replay of the first accepted press, then new frames.
                (
                    0,
                    SinkStep::Gpdf(gp::press(gp::PAIRED_COUNTER + 1, 0x20, true)),
                ),
                (
                    10,
                    SinkStep::Gpdf(gp::press(gp::PAIRED_COUNTER + 2 + presses, 0x22, true)),
                ),
                (20, SinkStep::Gpdf(gp::toggle(0x42 + presses as u8))),
            ],
            Cue::GreenPowerCommission => vec![
                (0, send(gp::commissioning_mode(), false)),
                (300, SinkStep::Gpdf(gp::commissioning())),
                (600, send(gp::pair_newcomer(ieee, short), false)),
                (900, SinkStep::Gpdf(gp::commissioning())),
                // A forwarded frame after the others shows they were handled.
                (1_000, SinkStep::Gpdf(gp::toggle(0x60))),
            ],
            Cue::GreenPowerTable => vec![(0, send(gp::proxy_table_request(), false))],
            Cue::GreenPowerRemove => vec![
                (0, send(gp::remove_switch(), true)),
                (
                    300,
                    SinkStep::Gpdf(gp::press(gp::PAIRED_COUNTER + 50, 0x20, true)),
                ),
                (400, SinkStep::Gpdf(gp::toggle(0x61))),
            ],
            _ => return,
        };
        if let Some(sink) = self.sink.as_mut() {
            if cue == Cue::GreenPowerPress {
                sink.presses += 1;
            }
            sink.steps
                .extend(steps.into_iter().map(|(after, step)| (now + after, step)));
        }
    }
    /// The remote sink's frames and its GPDs' frames that are due.
    fn green_power_sink_steps(&mut self, now: u64) {
        let Some(sink) = self.sink.as_mut() else {
            return;
        };
        while sink.steps.front().is_some_and(|step| step.0 <= now) {
            let Some((_, step)) = sink.steps.pop_front() else {
                break;
            };
            match step {
                SinkStep::Gpdf(gpdf) => {
                    let mut frame = MacFrame::new(
                        MAC_DATA,
                        0xFFFF,
                        MacAddr::Short(0xFFFF),
                        MacAddr::None,
                        gpdf.frame,
                    );
                    frame.seq = gpdf.sequence;
                    let channel = self.rcp.chan;
                    self.rcp
                        .receive(&mut self.out, &frame.encode(), channel, now);
                }
                SinkStep::Send { zcl, broadcast } => self.peers[sink.peer].send_aps_data(
                    ApsOut {
                        dst: if broadcast { 0xFFFD } else { COORDINATOR },
                        dst_ep: 242,
                        cluster: 0x0021,
                        profile: 0xA1E0,
                        src_ep: 242,
                    },
                    &zcl,
                    now,
                ),
            }
        }
    }
    /// The first light takes the first sensor's address.
    fn address_conflict(&mut self, now: u64) {
        let sensor = self
            .peers
            .iter()
            .find(|p| p.kind == Kind::Sensor)
            .and_then(Peer::short);
        if let (Some(short), Some(light)) = (
            sensor,
            self.peers.iter_mut().find(|p| p.kind == Kind::Light),
        ) {
            light.claim_address(short, now);
        }
    }
    /// A beacon of another network that uses the host's PAN identifier.
    fn foreign_beacon(&mut self, now: u64) {
        let mut payload = 0x4FFFu16.to_le_bytes().to_vec();
        payload.extend_from_slice(&[0, 0, 0, 0x22, 0x84]);
        payload.extend_from_slice(&FOREIGN_EXTENDED_PAN_ID.to_le_bytes());
        payload.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0]);
        let mut beacon = MacFrame::new(
            MAC_BEACON,
            self.rcp.panid,
            MacAddr::None,
            MacAddr::Short(0x0000),
            payload,
        );
        beacon.src_pan = Some(self.rcp.panid);
        eprintln!(
            "rcp: a beacon of another network with PAN identifier 0x{:04x}",
            self.rcp.panid
        );
        let chan = self.rcp.chan;
        self.rcp.receive(&mut self.out, &beacon.encode(), chan, now);
    }

    fn last_status(&mut self, tid: u8, status: u32) {
        self.out.push(spinel_frame(
            tid,
            SPINEL_CMD_IS,
            PROP_LAST_STATUS,
            &packed(status),
        ));
    }

    fn on_connect(&mut self) {
        self.rcp = Rcp::new(self.rcp.hwaddr);
        self.out.clear();
        self.last_status(0, STATUS_RESET_POWER_ON);
        for p in &mut self.peers {
            p.arm_replay();
            if p.cfg.quiet_after_reconnect && p.kind == Kind::Sensor && p.net.is_some() && !p.quiet
            {
                p.quiet = true;
                p.log("stops answering ZDO requests");
            }
            if p.cfg.silent_after_reconnect
                && p.kind == Kind::Sensor
                && p.net.is_some()
                && !p.silent
            {
                p.silent = true;
                p.log("stops acknowledging and answering requests");
            }
            if p.cfg.mute_lights_after_reconnect
                && p.kind == Kind::Light
                && p.net.is_some()
                && !p.silent
            {
                p.silent = true;
                p.log("stops acknowledging and answering requests; link status continues");
            }
        }
    }

    fn handle_spinel(&mut self, frame: &[u8], now: u64) {
        let Some(&hdr) = frame.first() else { return };
        if hdr & 0xC0 != 0x80 || hdr & 0x30 != 0 {
            return;
        }
        let tid = hdr & 0x0F;
        let Some((cmd, n)) = get_packed(&frame[1..]) else {
            return;
        };
        if cmd == SPINEL_CMD_RESET {
            self.rcp = Rcp::new(self.rcp.hwaddr);
            eprintln!("rcp: software reset");
            self.last_status(0, STATUS_RESET_SOFTWARE);
            return;
        }
        let rest = &frame[1 + n..];
        let Some((prop, m)) = get_packed(rest) else {
            return;
        };
        let value = &rest[m..];
        match cmd {
            SPINEL_CMD_GET => match self.rcp.get(prop) {
                Some(v) => self.out.push(spinel_frame(tid, SPINEL_CMD_IS, prop, &v)),
                None if prop == PROP_STREAM_RAW => {
                    self.last_status(tid, STATUS_INVALID_COMMAND_FOR_PROP)
                }
                None => self.last_status(tid, STATUS_PROP_NOT_FOUND),
            },
            SPINEL_CMD_SET if prop == PROP_STREAM_RAW => self.transmit(tid, value, now),
            SPINEL_CMD_SET
                if prop == PROP_PHY_CHAN && self.touchlink_channel(tid, value).is_some() => {}
            SPINEL_CMD_SET if prop == PROP_MAC_SCAN_STATE => {
                match self.rcp.scan_state(value, now) {
                    Ok(()) => {
                        let v = self.rcp.get(prop).unwrap_or_default();
                        self.out.push(spinel_frame(tid, SPINEL_CMD_IS, prop, &v));
                    }
                    Err(status) => self.last_status(tid, status),
                }
            }
            SPINEL_CMD_SET => match self.rcp.set(prop, value) {
                Ok(()) => {
                    let v = self.rcp.get(prop).unwrap_or_default();
                    self.out.push(spinel_frame(tid, SPINEL_CMD_IS, prop, &v));
                }
                Err(status) => self.last_status(tid, status),
            },
            SPINEL_CMD_INSERT | SPINEL_CMD_REMOVE => {
                let insert = cmd == SPINEL_CMD_INSERT;
                match self.rcp.insert_remove(prop, value, insert) {
                    Ok(()) => {
                        let reply = if insert {
                            SPINEL_CMD_INSERTED
                        } else {
                            SPINEL_CMD_REMOVED
                        };
                        self.out.push(spinel_frame(tid, reply, prop, value));
                    }
                    Err(status) => self.last_status(tid, status),
                }
            }
            _ => {}
        }
    }

    fn transmit(&mut self, tid: u8, value: &[u8], now: u64) {
        let Some(len) = le16(value, 0).map(usize::from) else {
            return self.last_status(tid, STATUS_PARSE_ERROR);
        };
        if len < 5 || value.len() < 2 + len {
            return self.last_status(tid, STATUS_PARSE_ERROR);
        }
        // aMaxPHYPacketSize: a radio cannot send a longer PSDU.
        if len > 127 {
            eprintln!("rcp: refused a {len}-byte PSDU");
            return self.last_status(tid, STATUS_INVALID_ARGUMENT);
        }
        let psdu = &value[2..2 + len - 2];
        let channel = value.get(2 + len).copied().unwrap_or(self.rcp.chan);
        // An RCP measuring energy cannot transmit until the scan ends.
        if !self.rcp.phy_enabled || self.rcp.scanning.is_some() {
            return self.last_status(tid, STATUS_INVALID_STATE);
        }
        let fc = le16(psdu, 0).unwrap_or(0);
        if let Some(acknowledged) = self.touchlink_frame(psdu, channel, now) {
            let unicast = fc & 0x20 != 0;
            self.last_status(
                tid,
                if unicast && !acknowledged {
                    STATUS_NO_ACK
                } else {
                    STATUS_OK
                },
            );
            return;
        }
        let mac = MacFrame::parse(psdu);
        let mut acked = false;
        // A remote peer is beyond the coordinator's range and hears only other peers.
        for peer in self.peers.iter_mut().filter(|p| p.reachable()) {
            acked |= peer.on_air(psdu, channel, now);
        }
        let expects_ack = fc & 0x20 != 0 && mac.as_ref().is_none_or(|f| !f.is_broadcast());
        let status = if expects_ack && !acked {
            STATUS_NO_ACK
        } else {
            STATUS_OK
        };
        self.last_status(tid, status);
    }

    fn tick(&mut self, now: u64) {
        self.script(now);
        self.green_power_sink_steps(now);
        // The Touchlink light's answers reach the radio only while it is on the light's
        // channel.
        if let Some(target) = &mut self.touchlink {
            while target.replies.front().is_some_and(|r| r.0 <= now) {
                if let Some((_, channel, psdu)) = target.replies.pop_front() {
                    self.rcp.receive(&mut self.out, &psdu, channel, now);
                }
            }
        }
        // A finished energy scan reports its channel and returns to idle, unsolicited.
        if let Some((channel, done)) = self.rcp.scanning
            && now >= done
        {
            self.rcp.scanning = None;
            let rssi = self.energy[usize::from(channel - 11)];
            self.out.push(spinel_frame(
                0,
                SPINEL_CMD_IS,
                PROP_MAC_ENERGY_SCAN_RESULT,
                &[channel, rssi as u8],
            ));
            self.out.push(spinel_frame(
                0,
                SPINEL_CMD_IS,
                PROP_MAC_SCAN_STATE,
                &[SCAN_STATE_IDLE],
            ));
        }
        // A light that recorded an answered probe repeats it once the host's radio is up.
        if self.rcp.phy_enabled && self.rcp.raw_enabled {
            for peer in &mut self.peers {
                peer.radio_up(now);
            }
        }
        let chan = self.rcp.chan;
        for i in 0..self.peers.len() {
            self.peers[i].tick(now, chan);
            while let Some(tx) = self.peers[i].pop_due(now) {
                let reachable = self.peers[i].reachable();
                let (mut acked, pending) = if reachable {
                    self.rcp.receive(&mut self.out, &tx.psdu, tx.channel, now)
                } else {
                    (false, false)
                };
                // Peers hear each other only where one of them is beyond the coordinator's
                // range, so peers in range keep joining the coordinator directly.
                for j in 0..self.peers.len() {
                    if j != i && !(reachable && self.peers[j].reachable()) {
                        acked |= self.peers[j].on_air(&tx.psdu, tx.channel, now);
                    }
                }
                self.peers[i].tx_done(tx.tag, acked, pending, now);
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Virtual peers
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Light,
    Sensor,
    /// A light beyond the coordinator's range: it joins through another light.
    Remote,
}

impl Kind {
    fn parse(s: &str) -> Option<Kind> {
        match s.trim() {
            "light" => Some(Kind::Light),
            "sensor" => Some(Kind::Sensor),
            "remote" => Some(Kind::Remote),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Kind::Light => "light",
            Kind::Sensor => "sensor",
            Kind::Remote => "remote",
        }
    }

    fn rx_on(self) -> bool {
        self != Kind::Sensor
    }

    fn capability(self) -> u8 {
        match self {
            Kind::Light | Kind::Remote => 0x8E,
            Kind::Sensor => 0x80,
        }
    }

    fn logical_type(self) -> u8 {
        match self {
            Kind::Light | Kind::Remote => 1,
            Kind::Sensor => 2,
        }
    }

    fn device_id(self) -> u16 {
        match self {
            Kind::Light | Kind::Remote => 0x0100,
            Kind::Sensor => 0x0302,
        }
    }

    fn model(self) -> &'static str {
        match self {
            Kind::Light => "RCP light",
            Kind::Sensor => "RCP sensor",
            Kind::Remote => "RCP remote light",
        }
    }

    fn clusters(self) -> &'static [u16] {
        match self {
            Kind::Light | Kind::Remote => &[0x0000, 0x0003, 0x0004, 0x0005, 0x0006],
            Kind::Sensor => &[0x0000, 0x0001, 0x0402],
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Beacon {
    pan: u16,
    coord: u16,
    ext_pan: u64,
    channel: u8,
}

fn parse_beacon(f: &MacFrame, channel: u8) -> Option<(Beacon, u8)> {
    let p = &f.payload;
    let superframe = le16(p, 0)?;
    if superframe & 0x8000 == 0 {
        return None;
    }
    let gts = *p.get(2)?;
    let mut i = 3;
    let gts_count = usize::from(gts & 7);
    if gts_count > 0 {
        i += 1 + 3 * gts_count;
    }
    let pending = *p.get(i)?;
    i += 1 + usize::from(pending & 7) * 2 + usize::from((pending >> 4) & 7) * 8;
    let z = p.get(i..i + 15)?;
    if z[0] != 0 || z[1] & 0x0F != 2 {
        return None;
    }
    let coord = match f.src {
        MacAddr::Short(s) => s,
        _ => COORDINATOR,
    };
    Some((
        Beacon {
            pan: f.src_pan?,
            coord,
            ext_pan: le64(z, 3)?,
            channel,
        },
        z[2],
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Join {
    Idle {
        next_attempt: u64,
    },
    Scanning {
        until: u64,
        channel: u8,
        found: Option<Beacon>,
    },
    Associating {
        beacon: Beacon,
        next_poll: u64,
        polls_left: u8,
    },
    AwaitKey {
        beacon: Beacon,
        short: u16,
        deadline: u64,
        next_poll: u64,
    },
    /// A secured rejoin to the parent, keeping the network key: waiting for the response.
    Rejoining {
        deadline: u64,
        next_poll: u64,
    },
    Joined,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LinkKey {
    Idle,
    Requesting { deadline: u64, tries: u8 },
    Verifying { deadline: u64 },
    Verified,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct NetState {
    short: u16,
    parent: u16,
    pan: u16,
    ext_pan: u64,
    channel: u8,
    nwk_key: [u8; 16],
    key_seq: u8,
    nwk_counter: u32,
    aps_counter: u32,
    tc_ieee: u64,
    tc_link_key: [u8; 16],
    link_key_verified: bool,
    /// A network key the trust center sent that is not active yet, with its sequence number.
    alt_key: Option<([u8; 16], u8)>,
    /// The key active before the last switch, still read, with its sequence number.
    prev_key: Option<([u8; 16], u8)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BindDst {
    Group(u16),
    Ext(u64, u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Binding {
    src_ep: u8,
    cluster: u16,
    dst: BindDst,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReportCfg {
    cluster: u16,
    attr: u16,
    dtype: u8,
    min: u16,
    max: u16,
    change: [u8; 8],
}

#[derive(Clone)]
struct PeerConfig {
    report_interval_ms: u64,
    link_key_request: bool,
    state_dir: Option<PathBuf>,
    green_power: Option<PathBuf>,
    quiet_after_reconnect: bool,
    silent_after_reconnect: bool,
    replay_after_reconnect: bool,
    /// Lights also serve the Analog Value cluster, whose description string a client may
    /// write and read at a length that needs APS fragmentation.
    analog_value: bool,
    /// The End Device Timeout Request value sleepy sensors send after joining.
    timeout_request: u8,
    /// Joined lights send a one-hop link status at this period; 0 never.
    link_status_ms: u64,
    /// Joined lights drop every unicast request once the host reconnects.
    mute_lights_after_reconnect: bool,
    /// The first device (a light or a sleepy sensor) is also an OTA Upgrade client
    /// (fixtures/ota_reactive.rs); the image bytes it receives are written to `ota_received`.
    ota_client: bool,
    ota_received: Option<PathBuf>,
    /// The OTA client, a sleepy sensor, is asleep when an update starts and then wakes at this
    /// period in milliseconds (fixtures/sleepy_ota.rs), logging what it did to the path.
    sleepy_ota: Option<(sleepy_ota::Wake, u64, PathBuf)>,
}

/// A request a light sent the coordinator, kept to repeat it unchanged later: the frame as
/// sent, its ZDO sequence number and whether the coordinator answered it.
struct Probe {
    psdu: Vec<u8>,
    sequence: u8,
    answered: bool,
}
/// Repeating the probe after the host reconnected: a coordinator that kept the light's frame
/// counter across its restart ignores it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Replay {
    Idle,
    /// The host reconnected; the probe goes out once its radio is up.
    Armed,
    Due(u64),
    /// Sent; an answer before this time means the coordinator accepted it.
    Sent(u64),
    Accepted,
    Rejected,
}
/// How long a replayed probe waits for the coordinator's answer.
const REPLAY_WAIT_MS: u64 = 3_000;
/// The host's radio is up; the replay follows after this delay, once the host's engine runs.
const REPLAY_DELAY_MS: u64 = 1_500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TxTag {
    Plain,
    AssocRequest,
    DataRequest,
}

struct Tx {
    due: u64,
    channel: u8,
    psdu: Vec<u8>,
    tag: TxTag,
}

struct Peer {
    index: usize,
    kind: Kind,
    ieee: u64,
    cfg: PeerConfig,
    /// Ignores ZDO requests (`quiet_after_reconnect`).
    quiet: bool,
    /// Drops unicast requests without an APS acknowledgement (`silent_after_reconnect`).
    silent: bool,
    net: Option<NetState>,
    join: Join,
    link: LinkKey,
    on: bool,
    bindings: Vec<Binding>,
    groups: Vec<u16>,
    reporting: Vec<ReportCfg>,
    mac_seq: u8,
    nwk_seq: u8,
    aps_counter: u8,
    zdo_seq: u8,
    zcl_seq: u8,
    awake_until: u64,
    next_poll: u64,
    next_report: u64,
    next_link_status: u64,
    outbox: VecDeque<Tx>,
    rx_counters: VecDeque<(u64, u32)>,
    aps_seen: VecDeque<(u16, u8)>,
    /// A joined light's own pairing window (Mgmt_Permit_Joining_req), its children and the
    /// broadcasts it relayed (NWK source and sequence).
    permit_until: u64,
    children: Vec<(u64, u16)>,
    relayed: VecDeque<(u16, u8)>,
    /// A router owes the coordinator a route record before its next unicast to it (after a
    /// many-to-one route request).
    route_record_due: bool,
    /// The link key this device joins with: derived from its install code, otherwise the
    /// default Trust Center link key.
    preconfigured: [u8; 16],
    /// The Green Power switch this light proxies for.
    green_power: Option<green_power_fixture::Fixture>,
    /// The OTA Upgrade client of the first device when `ota_client` is set.
    ota: ota_fixture::Client,
    /// The client's last request while it waits for the gateway's answer, to repeat it.
    ota_waiting: Option<OtaRequest>,
    /// This light is a Green Power sink (`World::sink`) recording what reaches its Green
    /// Power endpoint here.
    remote_sink: Option<PathBuf>,
    /// This light is a Zigbee Direct Device serving one virtual device.
    virtual_device: Option<VirtualDevice>,
    probe: Option<Probe>,
    replay: Replay,
    /// The Analog Value description a client wrote.
    description: String,
    /// Fragmented transfers being received, and the one being sent.
    reassemblies: Vec<Reassembly>,
    fragmenting: Option<Fragmenting>,
    /// Route discoveries (originator and identifier) this router answered or passed on.
    route_requests: VecDeque<(u16, u8)>,
    /// Route requests this device answered for itself.
    route_replies: u32,
    /// Devices whose announcements this device heard, most recent last, and how many
    /// announcements it heard in all.
    announcements: VecDeque<u64>,
    announcements_heard: u32,
    /// The end of the silent period of a sensor outage once it started.
    outage: Option<u64>,
    /// The scene table: group, scene, transition time and the extension sets as stored.
    scenes: Vec<StoredScene>,
    /// This light implements neither Add Scene nor Enhanced Add Scene and stores scenes only
    /// from its state with Store Scene (`--scene-add-unsupported`).
    scene_add_unsupported: bool,
    /// This sleepy sensor sends no periodic reports and never receives the coordinator's
    /// Check-in Response (`--reply-flood`).
    reply_flood: bool,
    /// The value, in 0.01 °C, of the next report of the reply flood under way.
    flood_next: Option<i16>,
    /// The sleepy OTA client's schedule (`sleepy_ota`).
    sleepy: Sleepy,
}

/// The sleepy OTA client's schedule: when it wakes next once it fell asleep (at the first
/// Image Notify), until when it polls after its last transmission and fast polls, and its
/// next temperature report in 0.01 °C.
#[derive(Default)]
struct Sleepy {
    next_wake: Option<u64>,
    listen_until: u64,
    fast_poll_until: u64,
    temperature: i16,
}
/// While it listens or fast polls the sleepy OTA client polls this often, the first time this
/// soon after it transmitted.
const SLEEPY_POLL_MS: u64 = 250;
const SLEEPY_FIRST_POLL_MS: u64 = 100;

/// The temperatures, in 0.01 °C, a reply flood reports, one report each: 20.00 °C up to, not
/// including, 21.00 °C.
const FLOOD_FIRST: i16 = 2_000;
const FLOOD_END: i16 = 2_100;
/// Reports a reply flood queues each tick, well within the `OUTBOX_MAX` frames the outbox
/// holds until the tick sends them, so none is dropped.
const FLOOD_PER_TICK: i16 = 8;

/// One entry of a light's scene table (ZCL8 3.7.2.3).
#[derive(Clone, Debug, PartialEq, Eq)]
struct StoredScene {
    group: u16,
    id: u8,
    transition: u16,
    extensions: Vec<u8>,
}
impl StoredScene {
    /// The on/off value its On/Off extension set holds.
    fn on(&self) -> Option<bool> {
        let mut p = &self.extensions[..];
        while p.len() >= 3 {
            let cluster = u16::from_le_bytes([p[0], p[1]]);
            let len = usize::from(p[2]);
            let value = p.get(3..3 + len)?;
            if cluster == 0x0006 && len >= 1 {
                return Some(value[0] == 1);
            }
            p = &p[3 + len..];
        }
        None
    }
}

/// A Zigbee Direct Virtual Device (Zigbee Direct 1.1) behind its Zigbee Direct Device light:
/// the light reports its join with joiner TLVs that mark it virtual, answers route requests for
/// it and takes the frames the trust center sends it, here the keys it receives.
struct VirtualDevice {
    ieee: u64,
    short: Option<u16>,
    /// Basic Authorization Keys received: the sequence number of the network key each names,
    /// and the key itself, checked against that network key when recorded.
    keys: Vec<(u8, [u8; 16])>,
    /// The trust center sent the virtual device a network key.
    network_key: bool,
}
impl VirtualDevice {
    /// The Basic Authorization Key of this device under a network key (Zigbee Direct 1.1,
    /// Annex B.3.1): the keyed MMO hash, with the MMO hash of the device's EUI-64 and the
    /// network key as key, of the byte 0x03.
    fn basic_key(&self, network_key: &[u8; 16]) -> [u8; 16] {
        let mut input = self.ieee.to_le_bytes().to_vec();
        input.extend_from_slice(network_key);
        hmac_mmo(&mmo_hash(&input), &[0x03])
    }
}

/// An OTA request the client sent and repeats when no answer arrives: a sleepy device whose
/// answer expired in its parent's queue while it slept asks again when it wakes.
struct OtaRequest {
    to: ApsOut,
    frame: Vec<u8>,
    due: u64,
    repeats: u8,
}
/// How long the OTA client waits for an answer before it repeats its request, and how often.
const OTA_REPEAT_MS: u64 = 3_000;
const OTA_REPEATS: u8 = 5;

/// Addressing for an outgoing APS data frame.
#[derive(Clone, Copy)]
struct ApsOut {
    dst: u16,
    dst_ep: u8,
    cluster: u16,
    profile: u16,
    src_ep: u8,
}

/// Context of an incoming ZCL request.
struct ZclIn {
    src: u16,
    src_ep: u8,
    cluster: u16,
    unicast: bool,
}

fn zcl_string(s: &str) -> (u8, Vec<u8>) {
    let mut v = vec![s.len() as u8];
    v.extend_from_slice(s.as_bytes());
    (0x42, v)
}

fn zcl_change_size(dtype: u8) -> Option<usize> {
    match dtype {
        0x20..=0x27 => Some(usize::from(dtype - 0x1F)),
        0x28..=0x2F => Some(usize::from(dtype - 0x27)),
        0x38 => Some(2),
        0x39 | 0xE0..=0xE2 => Some(4),
        0x3A => Some(8),
        _ => None,
    }
}

impl Peer {
    fn new(index: usize, kind: Kind, ieee: u64, seed: u8, cfg: PeerConfig) -> Self {
        Peer {
            index,
            kind,
            ieee,
            cfg,
            quiet: false,
            silent: false,
            net: None,
            join: Join::Idle { next_attempt: 0 },
            link: LinkKey::Idle,
            on: false,
            bindings: Vec::new(),
            groups: Vec::new(),
            reporting: Vec::new(),
            mac_seq: seed,
            nwk_seq: seed.wrapping_mul(7),
            aps_counter: seed.wrapping_mul(13),
            zdo_seq: seed.wrapping_mul(3),
            zcl_seq: seed.wrapping_mul(5),
            awake_until: 0,
            next_poll: 0,
            next_report: 0,
            next_link_status: 0,
            outbox: VecDeque::new(),
            rx_counters: VecDeque::new(),
            aps_seen: VecDeque::new(),
            permit_until: 0,
            children: Vec::new(),
            relayed: VecDeque::new(),
            route_record_due: false,
            preconfigured: DEFAULT_TC_LINK_KEY,
            green_power: None,
            remote_sink: None,
            virtual_device: None,
            probe: None,
            replay: Replay::Idle,
            description: String::new(),
            reassemblies: Vec::new(),
            fragmenting: None,
            route_requests: VecDeque::new(),
            route_replies: 0,
            announcements: VecDeque::new(),
            announcements_heard: 0,
            outage: None,
            ota: ota_fixture::Client::default(),
            ota_waiting: None,
            scenes: Vec::new(),
            scene_add_unsupported: false,
            reply_flood: false,
            flood_next: None,
            sleepy: Sleepy {
                temperature: 2_000,
                ..Sleepy::default()
            },
        }
    }

    // ----- replayed probe (`replay_after_reconnect`) -----

    /// A joined light asks the coordinator for its own network address once, and keeps the
    /// frame it sent.
    fn send_probe(&mut self, now: u64) {
        let Some(coordinator) = self.net.as_ref().map(|n| n.tc_ieee) else {
            return;
        };
        let sequence = self.next_zdo_seq();
        let mut payload = vec![sequence];
        payload.extend_from_slice(&coordinator.to_le_bytes());
        payload.extend_from_slice(&[0, 0]);
        self.send_aps_data(
            ApsOut {
                dst: COORDINATOR,
                dst_ep: 0,
                cluster: 0x0000,
                profile: 0,
                src_ep: 0,
            },
            &payload,
            now,
        );
        if let Some(tx) = self.outbox.back() {
            self.probe = Some(Probe {
                psdu: tx.psdu.clone(),
                sequence,
                answered: false,
            });
            self.log("asked the coordinator for its address (probe)");
        }
    }
    /// The coordinator answered NWK_addr_req `sequence`: the probe, or its replay.
    fn probe_answered(&mut self, sequence: u8) {
        let Some(probe) = self.probe.as_mut().filter(|p| p.sequence == sequence) else {
            return;
        };
        if !probe.answered {
            probe.answered = true;
            self.log("the coordinator answered the probe");
        } else if matches!(self.replay, Replay::Sent(_)) {
            self.replay = Replay::Accepted;
            self.log("the coordinator answered the replayed probe");
        } else {
            return;
        }
        self.persist();
    }
    /// The host reconnected: an answered probe is repeated once its radio is up.
    fn arm_replay(&mut self) {
        if self.replay == Replay::Idle && self.probe.as_ref().is_some_and(|p| p.answered) {
            self.replay = Replay::Armed;
        }
    }
    fn radio_up(&mut self, now: u64) {
        if self.replay == Replay::Armed {
            self.replay = Replay::Due(now + REPLAY_DELAY_MS);
        }
    }
    fn replay_tick(&mut self, now: u64) {
        match self.replay {
            Replay::Due(at) if now >= at => {
                let (Some(probe), Some(net)) = (&self.probe, &self.net) else {
                    return;
                };
                let frame = Tx {
                    due: now,
                    channel: net.channel,
                    psdu: probe.psdu.clone(),
                    tag: TxTag::Plain,
                };
                if self.outbox.len() >= OUTBOX_MAX {
                    self.outbox.pop_front();
                }
                self.outbox.push_back(frame);
                self.replay = Replay::Sent(now + REPLAY_WAIT_MS);
                self.log("repeated the probe unchanged");
            }
            Replay::Sent(until) if now >= until => {
                self.replay = Replay::Rejected;
                self.log("the coordinator ignored the repeated probe");
                self.persist();
            }
            _ => {}
        }
    }

    // ----- reply flood (`--reply-flood`) -----

    /// The `reply-flood` cue: a Poll Control Check-in to the coordinator's endpoint 1, with
    /// NWK security only as every frame of this device, then the flood's reports from this
    /// tick on.
    fn start_reply_flood(&mut self, now: u64) {
        let seq = self.next_zcl_seq();
        // Cluster-specific, server to client, default response disabled; Check-in, no payload.
        self.send_aps_data(
            ApsOut {
                dst: COORDINATOR,
                dst_ep: 1,
                cluster: POLL_CONTROL,
                profile: HA_PROFILE,
                src_ep: 1,
            },
            &[0x19, seq, 0x00],
            now,
        );
        self.flood_next = Some(FLOOD_FIRST);
        self.log(format!(
            "checks in, then sends {} temperature reports",
            FLOOD_END - FLOOD_FIRST
        ));
    }
    /// The next reports of the reply flood under way, each its own frame: Report Attributes
    /// of MeasuredValue (int16) to the coordinator's endpoint 1.
    fn flood_tick(&mut self, now: u64) {
        let Some(first) = self.flood_next else {
            return;
        };
        let end = first.saturating_add(FLOOD_PER_TICK).min(FLOOD_END);
        for value in first..end {
            let seq = self.next_zcl_seq();
            let mut z = vec![0x18, seq, 0x0A, 0x00, 0x00, 0x29];
            z.extend_from_slice(&value.to_le_bytes());
            self.send_aps_data(
                ApsOut {
                    dst: COORDINATOR,
                    dst_ep: 1,
                    cluster: TEMPERATURE_MEASUREMENT,
                    profile: HA_PROFILE,
                    src_ep: 1,
                },
                &z,
                now,
            );
        }
        self.flood_next = (end < FLOOD_END).then_some(end);
        if end == FLOOD_END {
            self.log("sent the last report of the flood");
        }
    }
    /// Whether `f` carries the coordinator's Poll Control Check-in Response to this device:
    /// a NWK-secured data frame from the coordinator whose APS data frame, without APS
    /// security as the Check-in it answers had none, holds ZCL cluster-specific command 0x00
    /// from client to server on Poll Control. Any repetition of it matches as well.
    fn check_in_response(&self, f: &MacFrame) -> bool {
        if f.ftype != MAC_DATA {
            return false;
        }
        let Some((h, hlen)) = NwkHeader::parse(&f.payload) else {
            return false;
        };
        if h.src != COORDINATOR
            || h.frame_type() != NWK_DATA
            || !h.secured()
            || self.short() != Some(h.dst)
        {
            return false;
        }
        let Some((aux, _)) = Aux::parse(&f.payload[hlen..]) else {
            return false;
        };
        let (Some(key), Some(src)) = (self.key_for(aux.key_seq), aux.src.or(h.src_ieee)) else {
            return false;
        };
        let Some((_, plain)) = ccm_open(&f.payload, hlen, &key, Some(src)) else {
            return false;
        };
        let Some((a, alen)) = ApsHeader::parse(&plain) else {
            return false;
        };
        a.frame_type() == 0
            && !a.secured()
            && a.cluster == POLL_CONTROL
            && a.profile == HA_PROFILE
            && matches!(plain.get(alen..alen + 3), Some(&[fc, _, 0x00]) if fc & 0x0F == 0x01)
    }

    /// Whether the coordinator hears this peer and this peer hears the coordinator.
    fn reachable(&self) -> bool {
        self.kind != Kind::Remote
    }

    fn log(&self, msg: impl std::fmt::Display) {
        eprintln!(
            "rcp-peer {} {} {}: {msg}",
            self.index,
            self.kind.name(),
            eui(self.ieee)
        );
    }

    // ----- persistence -----

    fn state_path(&self) -> Option<PathBuf> {
        self.cfg
            .state_dir
            .as_ref()
            .map(|d| d.join(format!("peer-{}.json", self.index)))
    }

    fn persist(&self) {
        let Some(path) = self.state_path() else {
            return;
        };
        let mut doc = json!({
            "kind": self.kind.name(),
            "ieee": format!("{:016x}", self.ieee),
            "joined": self.net.is_some(),
        });
        // What the coordinator did with the probe and its unchanged repetition.
        if self.probe.as_ref().is_some_and(|p| p.answered) {
            doc["probe"] = json!("answered");
        }
        match self.replay {
            Replay::Accepted => doc["replay"] = json!("accepted"),
            Replay::Rejected => doc["replay"] = json!("rejected"),
            _ => {}
        }
        // What tests observe: route requests answered, announcements heard (relayed by the
        // coordinator when no other router is around), the written description.
        doc["route_replies"] = json!(self.route_replies);
        doc["announcements"] = Value::Array(
            self.announcements
                .iter()
                .map(|ieee| json!(format!("{ieee:016x}")))
                .collect(),
        );
        doc["announcements_heard"] = json!(self.announcements_heard);
        doc["description"] = json!(self.description);
        if let Some(zvd) = &self.virtual_device {
            doc["virtual_device"] = json!({
                "ieee": format!("{:016x}", zvd.ieee),
                "short": zvd.short,
                "network_key": zvd.network_key,
                "keys": zvd.keys.iter().map(|(sequence, key)| json!({
                    "sequence": sequence,
                    "matches": self.key_for(Some(*sequence)).is_some_and(|n| zvd.basic_key(&n) == *key),
                })).collect::<Vec<_>>(),
            });
        }
        if let Some(n) = &self.net {
            doc["net"] = json!({
                "short": n.short,
                "parent": n.parent,
                "pan": n.pan,
                "ext_pan": format!("{:016x}", n.ext_pan),
                "channel": n.channel,
                "nwk_key": hex(&n.nwk_key),
                "key_seq": n.key_seq,
                "nwk_counter": n.nwk_counter,
                "aps_counter": n.aps_counter,
                "tc_ieee": format!("{:016x}", n.tc_ieee),
                "tc_link_key": hex(&n.tc_link_key),
                "link_key_verified": n.link_key_verified,
            });
            if let Some((key, seq)) = n.alt_key {
                doc["net"]["alt_key"] = json!(hex(&key));
                doc["net"]["alt_key_seq"] = json!(seq);
            }
            if let Some((key, seq)) = n.prev_key {
                doc["net"]["prev_key"] = json!(hex(&key));
                doc["net"]["prev_key_seq"] = json!(seq);
            }
            doc["on"] = json!(self.on);
            doc["groups"] = json!(self.groups);
            doc["scenes"] = Value::Array(
                self.scenes
                    .iter()
                    .map(|scene| {
                        json!({"group": scene.group, "scene": scene.id,
                            "transition": scene.transition, "extensions": hex(&scene.extensions)})
                    })
                    .collect(),
            );
            doc["reporting"] = Value::Array(
                self.reporting
                    .iter()
                    .map(|r| {
                        json!({"cluster": r.cluster, "attribute": r.attr, "type": r.dtype,
                            "min": r.min, "max": r.max, "change": hex(&r.change)})
                    })
                    .collect(),
            );
            doc["bindings"] = Value::Array(
                self.bindings
                    .iter()
                    .map(|b| match b.dst {
                        BindDst::Group(g) => {
                            json!({"src_ep": b.src_ep, "cluster": b.cluster, "group": g})
                        }
                        BindDst::Ext(e, ep) => json!({
                            "src_ep": b.src_ep, "cluster": b.cluster,
                            "ieee": format!("{e:016x}"), "dst_ep": ep
                        }),
                    })
                    .collect(),
            );
        }
        let tmp = path.with_extension("json.tmp");
        let result =
            std::fs::write(&tmp, doc.to_string()).and_then(|_| std::fs::rename(&tmp, &path));
        if let Err(e) = result {
            self.log(format!("state write failed: {e}"));
        }
    }

    /// Loads persisted state, including the IEEE address, when the file belongs to this kind.
    fn load(&mut self, path: &Path) -> Result<()> {
        let doc: Value = serde_json::from_slice(&std::fs::read(path)?)?;
        if doc["kind"].as_str() != Some(self.kind.name()) {
            bail!("state file kind differs");
        }
        let hex64 = |v: &Value| -> Option<u64> { u64::from_str_radix(v.as_str()?, 16).ok() };
        self.ieee = hex64(&doc["ieee"]).context("ieee")?;
        if doc["joined"].as_bool() != Some(true) {
            return Ok(());
        }
        let n = &doc["net"];
        let num = |k: &str| n[k].as_u64().with_context(|| format!("net.{k}"));
        let net = NetState {
            short: num("short")? as u16,
            parent: num("parent")? as u16,
            pan: num("pan")? as u16,
            ext_pan: hex64(&n["ext_pan"]).context("ext_pan")?,
            channel: num("channel")? as u8,
            nwk_key: n["nwk_key"].as_str().and_then(unhex16).context("nwk_key")?,
            key_seq: num("key_seq")? as u8,
            nwk_counter: (num("nwk_counter")? as u32).saturating_add(COUNTER_RESTORE_GAP),
            aps_counter: (num("aps_counter")? as u32).saturating_add(COUNTER_RESTORE_GAP),
            tc_ieee: hex64(&n["tc_ieee"]).context("tc_ieee")?,
            tc_link_key: n["tc_link_key"]
                .as_str()
                .and_then(unhex16)
                .context("tc_link_key")?,
            link_key_verified: n["link_key_verified"].as_bool().unwrap_or(false),
            alt_key: n["alt_key"]
                .as_str()
                .and_then(unhex16)
                .zip(n["alt_key_seq"].as_u64().map(|s| s as u8)),
            prev_key: n["prev_key"]
                .as_str()
                .and_then(unhex16)
                .zip(n["prev_key_seq"].as_u64().map(|s| s as u8)),
        };
        self.description = doc["description"].as_str().unwrap_or_default().to_owned();
        self.on = doc["on"].as_bool().unwrap_or(false);
        self.groups = doc["groups"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|g| g.as_u64().map(|g| g as u16))
                    .take(GROUPS_MAX)
                    .collect()
            })
            .unwrap_or_default();
        self.scenes = doc["scenes"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|scene| {
                        Some(StoredScene {
                            group: scene["group"].as_u64()? as u16,
                            id: scene["scene"].as_u64()? as u8,
                            transition: scene["transition"].as_u64()? as u16,
                            extensions: unhex(scene["extensions"].as_str()?)?,
                        })
                    })
                    .take(SCENES_MAX)
                    .collect()
            })
            .unwrap_or_default();
        self.reporting = doc["reporting"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|r| {
                        Some(ReportCfg {
                            cluster: r["cluster"].as_u64()? as u16,
                            attr: r["attribute"].as_u64()? as u16,
                            dtype: r["type"].as_u64()? as u8,
                            min: r["min"].as_u64()? as u16,
                            max: r["max"].as_u64()? as u16,
                            change: unhex(r["change"].as_str()?)?.try_into().ok()?,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.bindings = doc["bindings"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|b| {
                        let src_ep = b["src_ep"].as_u64()? as u8;
                        let cluster = b["cluster"].as_u64()? as u16;
                        let dst = match b["group"].as_u64() {
                            Some(g) => BindDst::Group(g as u16),
                            None => BindDst::Ext(hex64(&b["ieee"])?, b["dst_ep"].as_u64()? as u8),
                        };
                        Some(Binding {
                            src_ep,
                            cluster,
                            dst,
                        })
                    })
                    .take(BINDINGS_MAX)
                    .collect()
            })
            .unwrap_or_default();
        self.link = if net.link_key_verified {
            LinkKey::Verified
        } else {
            LinkKey::Idle
        };
        self.net = Some(net);
        self.join = Join::Joined;
        Ok(())
    }

    // ----- addressing -----

    fn channel(&self) -> Option<u8> {
        if let Some(n) = &self.net {
            return Some(n.channel);
        }
        match self.join {
            Join::Scanning { channel, .. } => Some(channel),
            Join::Associating { beacon, .. } | Join::AwaitKey { beacon, .. } => {
                Some(beacon.channel)
            }
            _ => None,
        }
    }

    fn pan(&self) -> Option<u16> {
        if let Some(n) = &self.net {
            return Some(n.pan);
        }
        match self.join {
            Join::Associating { beacon, .. } | Join::AwaitKey { beacon, .. } => Some(beacon.pan),
            _ => None,
        }
    }

    fn short(&self) -> Option<u16> {
        match (&self.net, self.join) {
            (Some(n), _) => Some(n.short),
            (None, Join::AwaitKey { short, .. }) => Some(short),
            _ => None,
        }
    }

    fn awake(&self, now: u64) -> bool {
        self.kind.rx_on() || now < self.awake_until
    }

    fn current_link_key(&self) -> [u8; 16] {
        self.net
            .as_ref()
            .map_or(self.preconfigured, |n| n.tc_link_key)
    }

    /// The network key with this sequence number: the active one, the next one the trust
    /// center sent, or the one active before the last switch.
    fn key_for(&self, seq: Option<u8>) -> Option<[u8; 16]> {
        let n = self.net.as_ref()?;
        let seq = seq?;
        [Some((n.nwk_key, n.key_seq)), n.alt_key, n.prev_key]
            .into_iter()
            .flatten()
            .find(|(_, s)| *s == seq)
            .map(|(key, _)| key)
    }

    /// Make the next network key the active one. Like many devices, this one starts its NWK
    /// frame counter again under the new key, and its counters of other senders too.
    fn switch_key(&mut self, seq: u8) {
        let Some(n) = self.net.as_mut() else { return };
        let Some((key, next)) = n.alt_key.filter(|(_, s)| *s == seq) else {
            return;
        };
        n.prev_key = Some((n.nwk_key, n.key_seq));
        n.nwk_key = key;
        n.key_seq = next;
        n.alt_key = None;
        n.nwk_counter = 0;
        self.rx_counters.clear();
        self.log(format!("switched to network key {next}"));
        self.persist();
    }

    // ----- transmit helpers -----

    fn queue(&mut self, now: u64, channel: u8, mut frame: MacFrame, tag: TxTag) {
        frame.seq = self.mac_seq;
        self.mac_seq = self.mac_seq.wrapping_add(1);
        if self.outbox.len() >= OUTBOX_MAX {
            self.log("outbox full; dropping oldest frame");
            self.outbox.pop_front();
        }
        self.outbox.push_back(Tx {
            due: now,
            channel,
            psdu: frame.encode(),
            tag,
        });
    }

    fn pop_due(&mut self, now: u64) -> Option<Tx> {
        if self.outbox.front()?.due <= now {
            self.outbox.pop_front()
        } else {
            None
        }
    }

    fn tx_done(&mut self, tag: TxTag, acked: bool, pending: bool, now: u64) {
        match tag {
            TxTag::AssocRequest if !acked => {
                self.log("association request not acknowledged");
                self.join = Join::Idle {
                    next_attempt: now + JOIN_RETRY_MS,
                };
            }
            TxTag::DataRequest if pending => {
                self.awake_until = self.awake_until.max(now + RX_WINDOW_MS);
            }
            _ => {}
        }
    }

    fn send_data_request(&mut self, now: u64, channel: u8, pan: u16, parent: u16, src: MacAddr) {
        let f = MacFrame::new(
            MAC_CMD,
            pan,
            MacAddr::Short(parent),
            src,
            vec![MAC_CMD_DATA_REQUEST],
        );
        self.queue(now, channel, f, TxTag::DataRequest);
    }

    fn send_nwk(&mut self, dst: u16, ftype: u8, payload: &[u8], now: u64) {
        self.send_nwk_radius(dst, ftype, payload, 30, now);
    }

    fn send_nwk_radius(&mut self, dst: u16, ftype: u8, payload: &[u8], radius: u8, now: u64) {
        if dst == COORDINATOR && self.route_record_due && self.kind.rx_on() {
            self.route_record_due = false;
            self.send_nwk(COORDINATOR, NWK_CMD, &[NWK_CMD_ROUTE_RECORD, 0], now);
        }
        let seq = self.nwk_seq;
        let Some(net) = self.net.as_mut() else {
            return;
        };
        self.nwk_seq = self.nwk_seq.wrapping_add(1);
        let broadcast = dst >= 0xFFF8;
        let discover: u16 = if broadcast || ftype == NWK_CMD { 0 } else { 1 };
        let header = NwkHeader {
            fc: u16::from(ftype) | (2 << 2) | (discover << 6) | 0x0200,
            dst,
            src: net.short,
            radius,
            seq,
            dst_ieee: None,
            src_ieee: Some(self.ieee),
            source_route: None,
        }
        .encode();
        let counter = net.nwk_counter;
        net.nwk_counter = counter.wrapping_add(1);
        let aux = Aux {
            control: NWK_SEC_CONTROL,
            counter,
            src: Some(self.ieee),
            key_seq: Some(net.key_seq),
        };
        let frame = ccm_seal(&header, &aux, &net.nwk_key, self.ieee, payload);
        let mac_dst = if broadcast { 0xFFFF } else { net.parent };
        let mac = MacFrame::new(
            MAC_DATA,
            net.pan,
            MacAddr::Short(mac_dst),
            MacAddr::Short(net.short),
            frame,
        );
        let channel = net.channel;
        let persist = net.nwk_counter % COUNTER_PERSIST_STEP == 0;
        self.queue(now, channel, mac, TxTag::Plain);
        if persist {
            self.persist();
        }
    }

    fn next_aps_counter(&mut self) -> u8 {
        let c = self.aps_counter;
        self.aps_counter = self.aps_counter.wrapping_add(1);
        c
    }

    fn send_aps_data(&mut self, o: ApsOut, payload: &[u8], now: u64) {
        let broadcast = o.dst >= 0xFFF8;
        // A unicast longer than one frame goes in acknowledged blocks.
        if !broadcast && payload.len() > APS_ROOM {
            self.send_fragmented(o, payload, now);
            return;
        }
        let mut f = vec![if broadcast { 0x08 } else { 0x00 }, o.dst_ep];
        f.extend_from_slice(&o.cluster.to_le_bytes());
        f.extend_from_slice(&o.profile.to_le_bytes());
        f.push(o.src_ep);
        f.push(self.next_aps_counter());
        f.extend_from_slice(payload);
        self.send_nwk(o.dst, NWK_DATA, &f, now);
    }

    /// APS command to the trust center secured with the current TC link key (key id 0).
    /// An APS command with NWK security only, as Verify-Key travels (Zigbee PRO 2023 4.4.7.1.3).
    fn send_aps_command_plain(&mut self, payload: &[u8], now: u64) {
        let counter = self.next_aps_counter();
        let mut frame = aps_command_header(false, counter);
        frame.extend_from_slice(payload);
        self.send_nwk(COORDINATOR, NWK_DATA, &frame, now);
    }
    fn send_aps_command_link(&mut self, payload: &[u8], now: u64) {
        let counter = self.next_aps_counter();
        let Some(net) = self.net.as_mut() else {
            return;
        };
        let sec_counter = net.aps_counter;
        net.aps_counter = sec_counter.wrapping_add(1);
        let aux = Aux {
            control: 0x20,
            counter: sec_counter,
            src: Some(self.ieee),
            key_seq: None,
        };
        let frame = ccm_seal(
            &aps_command_header(true, counter),
            &aux,
            &net.tc_link_key,
            self.ieee,
            payload,
        );
        let tc = COORDINATOR;
        self.send_nwk(tc, NWK_DATA, &frame, now);
    }

    // ----- state machine -----

    fn tick(&mut self, now: u64, rcp_chan: u8) {
        match self.join {
            Join::Idle { next_attempt } => {
                if self.net.is_none() && now >= next_attempt {
                    let channel = if (11..=26).contains(&rcp_chan) {
                        rcp_chan
                    } else {
                        11
                    };
                    self.join = Join::Scanning {
                        until: now + SCAN_MS,
                        channel,
                        found: None,
                    };
                    self.awake_until = now + SCAN_MS;
                    let f = MacFrame::new(
                        MAC_CMD,
                        0xFFFF,
                        MacAddr::Short(0xFFFF),
                        MacAddr::None,
                        vec![MAC_CMD_BEACON_REQUEST],
                    );
                    self.queue(now, channel, f, TxTag::Plain);
                }
            }
            Join::Scanning { until, found, .. } => {
                if now >= until {
                    match found {
                        Some(b) => {
                            let mut f = MacFrame::new(
                                MAC_CMD,
                                b.pan,
                                MacAddr::Short(b.coord),
                                MacAddr::Ext(self.ieee),
                                vec![MAC_CMD_ASSOC_REQUEST, self.kind.capability()],
                            );
                            f.pan_comp = false;
                            f.src_pan = Some(0xFFFF);
                            self.join = Join::Associating {
                                beacon: b,
                                next_poll: now + ASSOC_POLL_DELAY_MS,
                                polls_left: ASSOC_POLLS,
                            };
                            self.queue(now, b.channel, f, TxTag::AssocRequest);
                        }
                        None => {
                            self.join = Join::Idle {
                                next_attempt: now + JOIN_RETRY_MS,
                            }
                        }
                    }
                }
            }
            Join::Associating {
                beacon,
                next_poll,
                polls_left,
            } => {
                if now >= next_poll {
                    if polls_left == 0 {
                        self.log("no association response");
                        self.join = Join::Idle {
                            next_attempt: now + JOIN_RETRY_MS,
                        };
                    } else {
                        self.join = Join::Associating {
                            beacon,
                            next_poll: now + ASSOC_POLL_DELAY_MS,
                            polls_left: polls_left - 1,
                        };
                        let src = MacAddr::Ext(self.ieee);
                        self.send_data_request(now, beacon.channel, beacon.pan, beacon.coord, src);
                    }
                }
            }
            Join::AwaitKey {
                beacon,
                short,
                deadline,
                next_poll,
            } => {
                if now >= deadline {
                    self.log("network key not received; restarting join");
                    self.join = Join::Idle {
                        next_attempt: now + JOIN_RETRY_MS,
                    };
                } else if !self.kind.rx_on() && now >= next_poll {
                    self.join = Join::AwaitKey {
                        beacon,
                        short,
                        deadline,
                        next_poll: now + POLL_MS,
                    };
                    let src = MacAddr::Short(short);
                    self.send_data_request(now, beacon.channel, beacon.pan, beacon.coord, src);
                }
            }
            Join::Rejoining {
                deadline,
                next_poll,
            } => {
                if now >= deadline {
                    self.leave(now, "no rejoin response");
                } else if !self.kind.rx_on() && now >= next_poll {
                    self.join = Join::Rejoining {
                        deadline,
                        next_poll: now + POLL_MS,
                    };
                    if let Some(net) = self.net.clone() {
                        let src = MacAddr::Ext(self.ieee);
                        self.send_data_request(now, net.channel, net.pan, net.parent, src);
                    }
                }
            }
            Join::Joined => self.tick_joined(now),
        }
    }

    /// Leave announcing a rejoin, then ask the parent to rejoin with NWK security, as a
    /// device told to leave and rejoin does when it keeps the network key.
    fn rejoin(&mut self, now: u64) {
        let Some(net) = self.net.clone() else { return };
        self.send_nwk(0xFFFD, NWK_CMD, &[NWK_CMD_LEAVE, 0x20], now);
        let seq = self.nwk_seq;
        self.nwk_seq = self.nwk_seq.wrapping_add(1);
        let header = NwkHeader {
            fc: u16::from(NWK_CMD) | (2 << 2) | 0x0200,
            dst: net.parent,
            src: net.short,
            radius: 1,
            seq,
            dst_ieee: None,
            src_ieee: Some(self.ieee),
            source_route: None,
        }
        .encode();
        let Some(state) = self.net.as_mut() else {
            return;
        };
        let counter = state.nwk_counter;
        state.nwk_counter = counter.wrapping_add(1);
        let aux = Aux {
            control: NWK_SEC_CONTROL,
            counter,
            src: Some(self.ieee),
            key_seq: Some(net.key_seq),
        };
        let frame = ccm_seal(
            &header,
            &aux,
            &net.nwk_key,
            self.ieee,
            &[NWK_CMD_REJOIN_REQUEST, self.kind.capability()],
        );
        let mac = MacFrame::new(
            MAC_DATA,
            net.pan,
            MacAddr::Short(net.parent),
            MacAddr::Ext(self.ieee),
            frame,
        );
        self.log("rejoining the parent");
        self.join = Join::Rejoining {
            deadline: now + KEY_WAIT_MS,
            next_poll: now + POLL_MS,
        };
        self.queue(now, net.channel, mac, TxTag::Plain);
    }

    /// The parent answered a rejoin: keep the network under the address it gives. Unsolicited,
    /// from the parent while joined, it gives this device a new address after an address
    /// conflict (3.6.1.9).
    fn on_rejoin_response(&mut self, h: &NwkHeader, p: &[u8], now: u64) {
        let (Some(short), Some(&status)) = (le16(p, 1), p.get(3)) else {
            return;
        };
        if self.join == Join::Joined {
            let from_parent = self.net.as_ref().is_some_and(|n| n.parent == h.src);
            if !from_parent || status != 0 {
                return;
            }
            if let Some(net) = self.net.as_mut() {
                net.short = short;
            }
            self.log(format!("parent gave a new address 0x{short:04x}"));
            self.announce(now);
            self.persist();
            return;
        }
        if !matches!(self.join, Join::Rejoining { .. }) {
            return;
        }
        if status != 0 {
            self.leave(now, "rejoin refused");
            return;
        }
        let Some(net) = self.net.as_mut() else { return };
        net.short = short;
        self.join = Join::Joined;
        self.log(format!("rejoined as 0x{short:04x}"));
        self.announce(now);
        if !self.kind.rx_on() {
            // A rejoined end device asks its parent for its timeout again.
            let timeout = self.cfg.timeout_request;
            self.send_nwk(
                COORDINATOR,
                NWK_CMD,
                &[NWK_CMD_ED_TIMEOUT_REQUEST, timeout, 0],
                now,
            );
            self.next_poll = now + POLL_MS;
            self.next_report = now + self.cfg.report_interval_ms;
        }
        self.persist();
    }
    /// Broadcast this device's Device_annce.
    fn announce(&mut self, now: u64) {
        let Some(short) = self.short() else { return };
        let zdo_seq = self.next_zdo_seq();
        let mut annce = vec![zdo_seq];
        annce.extend_from_slice(&short.to_le_bytes());
        annce.extend_from_slice(&self.ieee.to_le_bytes());
        annce.push(self.kind.capability());
        self.send_aps_data(
            ApsOut {
                dst: 0xFFFD,
                dst_ep: 0,
                cluster: 0x0013,
                profile: 0,
                src_ep: 0,
            },
            &annce,
            now,
        );
    }
    /// Another device uses this router's address: take a new one and announce it.
    fn change_address(&mut self, now: u64) {
        let Some(net) = self.net.as_mut() else { return };
        let old = net.short;
        let fresh = child_address(self.ieee.rotate_left(13) ^ u64::from(old), net.parent);
        net.short = if fresh == old {
            fresh.wrapping_add(1).max(1)
        } else {
            fresh
        };
        let short = net.short;
        self.log(format!(
            "address conflict on 0x{old:04x}; now 0x{short:04x}"
        ));
        self.announce(now);
        self.persist();
    }
    /// Take `short` as this device's address, as a device that picked an address another
    /// one holds, and announce it.
    fn claim_address(&mut self, short: u16, now: u64) {
        let Some(net) = self.net.as_mut() else { return };
        net.short = short;
        self.log(format!(
            "takes address 0x{short:04x}, which another device uses"
        ));
        self.announce(now);
        self.persist();
    }

    /// A sleepy device stops polling, reporting and receiving for `duration` milliseconds.
    fn go_silent(&mut self, now: u64, duration: u64) {
        if self.kind.rx_on() {
            return;
        }
        self.outage = Some(now + duration);
        self.awake_until = 0;
        self.log(format!("goes silent for {duration} ms"));
    }

    fn tick_joined(&mut self, now: u64) {
        let Some(net) = self.net.clone() else { return };
        self.fragment_tick(now);
        if self.outage.is_some_and(|until| now < until) {
            return;
        }
        if !self.kind.rx_on() && now >= self.next_poll && self.polls(now) {
            self.next_poll = now
                + if self.sleepy.next_wake.is_some() {
                    SLEEPY_POLL_MS
                } else {
                    POLL_MS
                };
            let src = MacAddr::Short(net.short);
            self.send_data_request(now, net.channel, net.pan, net.parent, src);
        }
        self.ota_tick(now);
        self.sleepy_tick(now);
        // The reply-flood sensor reports only in its flood, so a test counts its reports, and
        // the sleepy OTA client only when it wakes.
        if self.kind == Kind::Sensor
            && !self.reply_flood
            && !self.sleepy_client()
            && now >= self.next_report
        {
            self.next_report = now + self.cfg.report_interval_ms;
            self.report(0x0402, 0x0000, now);
        }
        self.flood_tick(now);
        // A router lists the coordinator, its one neighbor here, at the best cost both ways
        // to the routers around it, one hop only (Zigbee PRO 3.6.3.4).
        if self.kind == Kind::Light && self.cfg.link_status_ms > 0 && now >= self.next_link_status {
            self.next_link_status = now + self.cfg.link_status_ms;
            self.send_nwk_radius(
                0xFFFC,
                NWK_CMD,
                &[NWK_CMD_LINK_STATUS, 0x61, 0x00, 0x00, 0x11],
                1,
                now,
            );
        }
        if self.cfg.replay_after_reconnect && self.kind == Kind::Light {
            if self.probe.is_none() {
                self.send_probe(now);
            }
            self.replay_tick(now);
        }
        match self.link {
            LinkKey::Requesting { deadline, tries } if now >= deadline => {
                if tries < LINK_KEY_TRIES {
                    self.request_link_key(now, tries + 1);
                } else {
                    self.log("TC link key request failed");
                    self.link = LinkKey::Failed;
                }
            }
            LinkKey::Verifying { deadline } if now >= deadline => {
                self.log("TC link key verification failed: no confirm key");
                self.link = LinkKey::Failed;
            }
            _ => {}
        }
    }

    fn request_link_key(&mut self, now: u64, tries: u8) {
        self.link = LinkKey::Requesting {
            deadline: now + LINK_KEY_TIMEOUT_MS,
            tries,
        };
        self.send_aps_command_link(&[APS_CMD_REQUEST_KEY, KEY_TYPE_TC_LINK], now);
    }

    fn complete_join(
        &mut self,
        beacon: Beacon,
        short: u16,
        key: [u8; 16],
        key_seq: u8,
        tc: u64,
        now: u64,
    ) {
        self.net = Some(NetState {
            short,
            parent: beacon.coord,
            pan: beacon.pan,
            ext_pan: beacon.ext_pan,
            channel: beacon.channel,
            nwk_key: key,
            key_seq,
            nwk_counter: 0,
            aps_counter: 0,
            tc_ieee: tc,
            tc_link_key: self.preconfigured,
            link_key_verified: false,
            alt_key: None,
            prev_key: None,
        });
        self.join = Join::Joined;
        self.rx_counters.clear();
        self.log(format!(
            "joined pan 0x{:04x} channel {} short 0x{short:04x}",
            beacon.pan, beacon.channel
        ));
        let zdo_seq = self.next_zdo_seq();
        let mut annce = vec![zdo_seq];
        annce.extend_from_slice(&short.to_le_bytes());
        annce.extend_from_slice(&self.ieee.to_le_bytes());
        annce.push(self.kind.capability());
        self.send_aps_data(
            ApsOut {
                dst: 0xFFFD,
                dst_ep: 0,
                cluster: 0x0013,
                profile: 0,
                src_ep: 0,
            },
            &annce,
            now,
        );
        if !self.kind.rx_on() {
            let timeout = self.cfg.timeout_request;
            self.send_nwk(
                COORDINATOR,
                NWK_CMD,
                &[NWK_CMD_ED_TIMEOUT_REQUEST, timeout, 0],
                now,
            );
            self.next_poll = now + POLL_MS;
            self.next_report = now + self.cfg.report_interval_ms;
        }
        if self.cfg.link_key_request {
            self.request_link_key(now, 1);
        }
        self.persist();
    }

    fn leave(&mut self, now: u64, reason: &str) {
        if self.net.is_some() {
            self.send_nwk(0xFFFD, NWK_CMD, &[NWK_CMD_LEAVE, 0x00], now);
        }
        self.log(format!("left network ({reason})"));
        self.forget(now);
    }

    /// A factory reset: the device forgets its network and everything it held without
    /// telling the network, and joins again, as a new device, a network that permits joining.
    fn factory_reset(&mut self, now: u64) {
        self.log("factory reset");
        self.forget(now);
    }

    /// Forget the network and the tables kept for it; the device then looks for a network.
    fn forget(&mut self, now: u64) {
        self.net = None;
        self.join = Join::Idle {
            next_attempt: now + JOIN_RETRY_MS,
        };
        self.link = LinkKey::Idle;
        self.on = false;
        self.bindings.clear();
        self.groups.clear();
        self.scenes.clear();
        self.reporting.clear();
        self.rx_counters.clear();
        self.aps_seen.clear();
        self.awake_until = 0;
        self.permit_until = 0;
        self.children.clear();
        self.relayed.clear();
        self.persist();
    }

    fn next_zdo_seq(&mut self) -> u8 {
        let s = self.zdo_seq;
        self.zdo_seq = s.wrapping_add(1);
        s
    }

    // ----- receive path -----

    /// A frame transmitted by the RCP. Returns whether this peer acknowledged it.
    fn on_air(&mut self, psdu: &[u8], channel: u8, now: u64) -> bool {
        if self.channel() != Some(channel) || !self.awake(now) {
            return false;
        }
        let Some(f) = MacFrame::parse(psdu) else {
            return false;
        };
        if f.ftype == MAC_BEACON {
            if let Join::Scanning {
                until,
                channel: ch,
                found: None,
            } = self.join
                && let Some((b, caps)) = parse_beacon(&f, ch)
            {
                let capacity = if self.kind.rx_on() { 0x04 } else { 0x80 };
                if caps & capacity != 0 {
                    self.join = Join::Scanning {
                        until,
                        channel: ch,
                        found: Some(b),
                    };
                }
            }
            return false;
        }
        if f.ftype != MAC_DATA && f.ftype != MAC_CMD {
            return false;
        }
        let pan_ok = match f.dst_pan {
            Some(0xFFFF) => true,
            Some(p) => Some(p) == self.pan(),
            None => false,
        };
        let to_me = match f.dst {
            MacAddr::Short(0xFFFF) => true,
            MacAddr::Short(s) => self.short().is_some_and(|me| me == s && s < 0xFFF8),
            MacAddr::Ext(e) => e == self.ieee,
            MacAddr::None => false,
        };
        if !pan_ok || !to_me {
            return false;
        }
        // The reply-flood sensor never receives the coordinator's Check-in Response, sent or
        // repeated: no MAC acknowledgement, so no APS acknowledgement or other effect either.
        if self.reply_flood && self.check_in_response(&f) {
            self.log("missed the coordinator's Check-in Response");
            return false;
        }
        let unicast = !f.is_broadcast();
        if f.pending && unicast {
            self.awake_until = self.awake_until.max(now + RX_WINDOW_MS);
        }
        if !f.security {
            match f.ftype {
                MAC_CMD => self.on_mac_command(&f, now),
                _ => self.on_nwk(&f.payload, now),
            }
        }
        f.ack_req && unicast
    }

    fn on_mac_command(&mut self, f: &MacFrame, now: u64) {
        match f.command() {
            Some(MAC_CMD_BEACON_REQUEST) => self.offer_beacon(now),
            Some(MAC_CMD_ASSOC_REQUEST) => self.admit_child(f, now),
            Some(MAC_CMD_ASSOC_RESPONSE) => self.on_association_response(f, now),
            _ => {}
        }
    }

    /// A joined light answers beacon requests while its own pairing window is open.
    fn offer_beacon(&mut self, now: u64) {
        let Some(net) = self.net.clone() else { return };
        if !self.kind.rx_on() || now >= self.permit_until {
            return;
        }
        // Superframe with association permitted, no GTS or pending addresses, then the
        // Zigbee beacon payload: protocol 0, PRO stack, router and end-device capacity.
        let mut payload = 0xCFFFu16.to_le_bytes().to_vec();
        payload.extend_from_slice(&[0, 0, 0, 0x22, 0x84]);
        payload.extend_from_slice(&net.ext_pan.to_le_bytes());
        payload.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0]);
        let mut beacon = MacFrame::new(
            MAC_BEACON,
            net.pan,
            MacAddr::None,
            MacAddr::Short(net.short),
            payload,
        );
        beacon.src_pan = Some(net.pan);
        self.queue(now, net.channel, beacon, TxTag::Plain);
    }

    /// A joined light accepts association while its pairing window is open and reports the
    /// new child to the trust center with APS Update Device.
    fn admit_child(&mut self, f: &MacFrame, now: u64) {
        let (Some(net), MacAddr::Ext(child)) = (self.net.clone(), f.src) else {
            return;
        };
        if !self.kind.rx_on() || now >= self.permit_until || f.dst != MacAddr::Short(net.short) {
            return;
        }
        let short = match self.children.iter().find(|(ieee, _)| *ieee == child) {
            Some(&(_, short)) => short,
            None if self.children.len() < CHILDREN_MAX => {
                let short = child_address(child, net.short);
                self.children.push((child, short));
                short
            }
            None => return,
        };
        self.log(format!("child {} associated as 0x{short:04x}", eui(child)));
        let mut payload = vec![MAC_CMD_ASSOC_RESPONSE];
        payload.extend_from_slice(&short.to_le_bytes());
        payload.push(0);
        let response = MacFrame::new(
            MAC_CMD,
            net.pan,
            MacAddr::Ext(child),
            MacAddr::Ext(self.ieee),
            payload,
        );
        self.queue(now, net.channel, response, TxTag::Plain);
        let mut update = vec![APS_CMD_UPDATE_DEVICE];
        update.extend_from_slice(&child.to_le_bytes());
        update.extend_from_slice(&short.to_le_bytes());
        update.push(0x01);
        self.send_aps_command_link(&update, now);
    }

    /// A tunnelled frame from the trust center goes to the child it names, without NWK
    /// security, as the child has no network key yet.
    fn deliver_tunnel(&mut self, p: &[u8], now: u64) {
        let (Some(net), Some(child)) = (self.net.clone(), le64(p, 1)) else {
            return;
        };
        if self
            .virtual_device
            .as_ref()
            .is_some_and(|v| v.ieee == child)
        {
            self.virtual_device_frame(p.get(9..).unwrap_or_default());
            return;
        }
        let Some(&(_, short)) = self.children.iter().find(|(ieee, _)| *ieee == child) else {
            return;
        };
        let mut frame = NwkHeader {
            fc: u16::from(NWK_DATA) | (2 << 2),
            dst: short,
            src: net.short,
            radius: 1,
            seq: self.nwk_seq,
            dst_ieee: None,
            src_ieee: None,
            source_route: None,
        }
        .encode();
        self.nwk_seq = self.nwk_seq.wrapping_add(1);
        frame.extend_from_slice(p.get(9..).unwrap_or_default());
        let mac = MacFrame::new(
            MAC_DATA,
            net.pan,
            MacAddr::Short(short),
            MacAddr::Short(net.short),
            frame,
        );
        self.queue(now, net.channel, mac, TxTag::Plain);
    }

    /// A light relays unicasts between the coordinator and its children and rebroadcasts its
    /// children's broadcasts once, securing each hop with its own identity and counter.
    /// Returns whether the frame was another device's unicast, which needs nothing more.
    fn relay(&mut self, h: &NwkHeader, hlen: usize, bytes: &[u8], now: u64) -> bool {
        let Some(net) = self.net.clone() else {
            return false;
        };
        let child = |short: u16| self.children.iter().any(|(_, s)| *s == short);
        let next = if h.dst == COORDINATOR && child(h.src) {
            COORDINATOR
        } else if h.src == COORDINATOR && child(h.dst) {
            h.dst
        } else if h.dst >= 0xFFF8
            && child(h.src)
            && h.radius > 1
            && !self.relayed.contains(&(h.src, h.seq))
        {
            0xFFFF
        } else {
            return h.dst < 0xFFF8 && h.dst != net.short;
        };
        if !h.secured() {
            return next != 0xFFFF;
        }
        let Some((aux, _)) = Aux::parse(&bytes[hlen..]) else {
            return true;
        };
        let Some(key) = self.key_for(aux.key_seq) else {
            return true;
        };
        let Some((_, mut plain)) = aux
            .src
            .or(h.src_ieee)
            .and_then(|src| ccm_open(bytes, hlen, &key, Some(src)))
        else {
            return true;
        };
        if next == COORDINATOR
            && h.frame_type() == NWK_CMD
            && plain.first() == Some(&NWK_CMD_ROUTE_RECORD)
        {
            // A route record collects every relay on its way to the concentrator.
            if let Some(count) = plain.get_mut(1) {
                *count += 1;
            }
            plain.extend_from_slice(&net.short.to_le_bytes());
        }
        if h.src == COORDINATOR
            && let Some((index, relays)) = &h.source_route
            && (*index != 0 || relays.first() != Some(&net.short))
        {
            // This light is the last relay: the route must name it with index 0.
            self.log(format!(
                "malformed source route (index {index}, relays {relays:04x?}); dropped"
            ));
            return true;
        }
        if next == 0xFFFF {
            if self.relayed.len() >= RELAYED_MAX {
                self.relayed.pop_front();
            }
            self.relayed.push_back((h.src, h.seq));
        }
        let header = NwkHeader {
            radius: h.radius.saturating_sub(1),
            ..h.clone()
        }
        .encode();
        let Some(state) = self.net.as_mut() else {
            return true;
        };
        let counter = state.nwk_counter;
        state.nwk_counter = counter.wrapping_add(1);
        let aux = Aux {
            control: NWK_SEC_CONTROL,
            counter,
            src: Some(self.ieee),
            key_seq: Some(net.key_seq),
        };
        let frame = ccm_seal(&header, &aux, &net.nwk_key, self.ieee, &plain);
        let mac = MacFrame::new(
            MAC_DATA,
            net.pan,
            MacAddr::Short(next),
            MacAddr::Short(net.short),
            frame,
        );
        self.queue(now, net.channel, mac, TxTag::Plain);
        next != 0xFFFF
    }

    fn on_association_response(&mut self, f: &MacFrame, now: u64) {
        if f.dst != MacAddr::Ext(self.ieee) {
            return;
        }
        let Join::Associating { beacon, .. } = self.join else {
            return;
        };
        let (Some(short), Some(&status)) = (le16(&f.payload, 1), f.payload.get(3)) else {
            return;
        };
        if status != 0 {
            self.log(format!("association refused with status 0x{status:02x}"));
            self.join = Join::Idle {
                next_attempt: now + JOIN_RETRY_MS,
            };
            return;
        }
        self.log(format!(
            "associated as 0x{short:04x}; waiting for network key"
        ));
        self.join = Join::AwaitKey {
            beacon,
            short,
            deadline: now + KEY_WAIT_MS,
            next_poll: now + POLL_MS,
        };
    }

    fn rx_counter_ok(&self, src: u64, counter: u32) -> bool {
        self.rx_counters
            .iter()
            .find(|(s, _)| *s == src)
            .is_none_or(|(_, last)| counter > *last)
    }

    fn record_rx_counter(&mut self, src: u64, counter: u32) {
        self.rx_counters.retain(|(s, _)| *s != src);
        if self.rx_counters.len() >= RX_COUNTERS_MAX {
            self.rx_counters.pop_front();
        }
        self.rx_counters.push_back((src, counter));
    }

    fn on_nwk(&mut self, bytes: &[u8], now: u64) {
        let Some((h, hlen)) = NwkHeader::parse(bytes) else {
            return;
        };
        let Some(me) = self.short() else { return };
        if !self.children.is_empty() && self.relay(&h, hlen, bytes, now) {
            return;
        }
        let for_virtual = self
            .virtual_device
            .as_ref()
            .is_some_and(|v| v.short == Some(h.dst));
        let for_me = h.dst == me
            || for_virtual
            || match h.dst {
                0xFFFF => true,
                0xFFFB..=0xFFFD => self.kind.rx_on(),
                _ => false,
            };
        if !for_me {
            return;
        }
        let payload = if h.secured() {
            let Some((aux, _)) = Aux::parse(&bytes[hlen..]) else {
                return;
            };
            let key = (aux.key_id() == 1)
                .then(|| self.key_for(aux.key_seq))
                .flatten();
            let Some(key) = key else {
                self.log("NWK frame with unknown key dropped");
                return;
            };
            let Some(src) = aux.src.or(h.src_ieee) else {
                return;
            };
            if !self.rx_counter_ok(src, aux.counter) {
                self.log(format!(
                    "NWK frame counter {} from {} replayed; dropped",
                    aux.counter,
                    eui(src)
                ));
                return;
            }
            let Some((_, plain)) = ccm_open(bytes, hlen, &key, Some(src)) else {
                self.log("NWK MIC check failed; dropped");
                return;
            };
            // A frame under the next key the trust center sent means the network switched.
            if let Some(seq) = aux.key_seq
                && self
                    .net
                    .as_ref()
                    .is_some_and(|n| n.alt_key.is_some_and(|(_, s)| s == seq))
            {
                self.switch_key(seq);
            }
            self.record_rx_counter(src, aux.counter);
            plain
        } else {
            if !matches!(self.join, Join::AwaitKey { .. }) || h.frame_type() != NWK_DATA {
                return;
            }
            bytes[hlen..].to_vec()
        };
        // A router repeats every broadcast of another device once while its radius allows;
        // route requests follow their own rule.
        let route_request =
            h.frame_type() == NWK_CMD && payload.first() == Some(&NWK_CMD_ROUTE_REQUEST);
        if h.dst >= 0xFFF8
            && h.secured()
            && h.src != me
            && h.radius > 1
            && self.kind.rx_on()
            && !route_request
            && !self.relayed.contains(&(h.src, h.seq))
        {
            if self.relayed.len() >= RELAYED_MAX {
                self.relayed.pop_front();
            }
            self.relayed.push_back((h.src, h.seq));
            self.rebroadcast(&h, &payload, now);
        }
        match h.frame_type() {
            NWK_DATA if for_virtual => self.virtual_device_frame(&payload),
            NWK_CMD if !for_virtual => self.on_nwk_command(&h, me, &payload, now),
            NWK_DATA => self.on_aps(&h, &payload, now),
            _ => {}
        }
    }
    /// The Zigbee Direct Device reports its virtual device's join: APS Update Device with the
    /// virtual device's address it chose and joiner TLVs whose Device Capability Extension
    /// marks it virtual.
    fn virtual_device_join(&mut self, now: u64) {
        let (Some(net), Some(zvd)) = (self.net.clone(), self.virtual_device.as_mut()) else {
            return;
        };
        let short = child_address(zvd.ieee, net.short);
        zvd.short = Some(short);
        let mut update = vec![APS_CMD_UPDATE_DEVICE];
        update.extend_from_slice(&zvd.ieee.to_le_bytes());
        update.extend_from_slice(&short.to_le_bytes());
        update.push(0x01);
        update.extend_from_slice(&[
            TLV_JOINER_ENCAPSULATION,
            3,
            TLV_DEVICE_CAPABILITY_EXTENSION,
            1,
            0x01,
            0x00,
        ]);
        let ieee = zvd.ieee;
        self.log(format!(
            "virtual device {} joins as 0x{short:04x}",
            eui(ieee)
        ));
        self.send_aps_command_link(&update, now);
        self.persist();
    }
    /// An APS frame the trust center sent the virtual device, directly or tunnelled: a
    /// Transport-Key command protected with the key-transport or key-load key of its link key
    /// (the default trust center link key) is recorded.
    fn virtual_device_frame(&mut self, frame: &[u8]) {
        let Some(tc) = self.net.as_ref().map(|n| n.tc_ieee) else {
            return;
        };
        let Some((a, alen)) = ApsHeader::parse(frame) else {
            return;
        };
        let Some((aux, _)) = Aux::parse(frame.get(alen..).unwrap_or_default()) else {
            return;
        };
        let key = match aux.key_id() {
            2 if a.secured() => key_transport_key(&DEFAULT_TC_LINK_KEY),
            3 if a.secured() => key_load_key(&DEFAULT_TC_LINK_KEY),
            _ => {
                self.log("virtual device frame without key-transport security ignored");
                return;
            }
        };
        let Some((_, plain)) = ccm_open(frame, alen, &key, Some(tc)) else {
            self.log("virtual device frame failed its MIC check");
            return;
        };
        let (Some(&APS_CMD_TRANSPORT_KEY), Some(&kind), Some(key), Some(&sequence)) =
            (plain.first(), plain.get(1), plain.get(2..18), plain.get(18))
        else {
            return;
        };
        let Some(zvd) = self.virtual_device.as_mut() else {
            return;
        };
        match kind {
            KEY_TYPE_BASIC_AUTHORIZATION if le64(&plain, 19) == Some(zvd.ieee) => {
                if zvd.keys.len() < 8 {
                    zvd.keys.push((sequence, key.try_into().expect("16 bytes")));
                }
                self.log(format!(
                    "virtual device received a basic authorization key for network key {sequence}"
                ));
            }
            KEY_TYPE_NETWORK => {
                zvd.network_key = true;
                self.log("virtual device received a network key");
            }
            _ => return,
        }
        self.persist();
    }

    fn on_nwk_command(&mut self, h: &NwkHeader, me: u16, p: &[u8], now: u64) {
        match p.first() {
            Some(&NWK_CMD_LEAVE) => {
                let options = p.get(1).copied().unwrap_or(0);
                let targeted = h.dst == me || h.dst_ieee == Some(self.ieee);
                // A leave request with rejoin: the device keeps the network key and rejoins
                // its parent with NWK security.
                if targeted && options & 0x40 != 0 && options & 0x20 != 0 {
                    self.log("NWK leave request with rejoin");
                    self.rejoin(now);
                } else if targeted && options & 0x40 != 0 {
                    self.leave(now, "NWK leave request");
                }
            }
            Some(&NWK_CMD_ED_TIMEOUT_RESPONSE) => {
                let status = p.get(1).copied().unwrap_or(0xFF);
                self.log(format!("end device timeout response status {status}"));
            }
            Some(&NWK_CMD_REJOIN_RESPONSE) => self.on_rejoin_response(h, p, now),
            // Network status: an address conflict on this device's address (3.6.1.9).
            Some(&NWK_CMD_NETWORK_STATUS)
                if p.get(1) == Some(&NWK_STATUS_ADDRESS_CONFLICT)
                    && le16(p, 2) == Some(me)
                    && self.kind.rx_on() =>
            {
                self.change_address(now);
            }
            // Network update: the network moves to another PAN identifier (3.4.10).
            Some(&NWK_CMD_NETWORK_UPDATE) => {
                let (Some(epid), Some(pan)) = (le64(p, 2), le16(p, 11)) else {
                    return;
                };
                if let Some(net) = self.net.as_mut()
                    && net.ext_pan == epid
                    && net.pan != pan
                {
                    net.pan = pan;
                    self.log(format!("moved to PAN identifier 0x{pan:04x}"));
                    self.persist();
                }
            }
            // A route request of a route discovery (not many-to-one): a router answers for
            // itself and passes it on once otherwise; answers go back towards the coordinator.
            Some(&NWK_CMD_ROUTE_REQUEST) if p.get(1).is_some_and(|o| o & 0x18 == 0) => {
                let (Some(&id), Some(destination), Some(&cost)) = (p.get(2), le16(p, 3), p.get(5))
                else {
                    return;
                };
                // Each discovery (originator and identifier) is handled once.
                if !self.kind.rx_on() || self.route_requests.contains(&(h.src, id)) {
                    return;
                }
                if self.route_requests.len() >= RELAYED_MAX {
                    self.route_requests.pop_front();
                }
                self.route_requests.push_back((h.src, id));
                // A Zigbee Direct Device answers for its virtual device, as a parent for its
                // end device.
                let virtual_device = self
                    .virtual_device
                    .as_ref()
                    .filter(|v| v.short == Some(destination))
                    .map(|v| v.ieee);
                if destination == me || virtual_device.is_some() {
                    if h.src != COORDINATOR {
                        return;
                    }
                    let mut reply = vec![NWK_CMD_ROUTE_REPLY, 0x20, id];
                    reply.extend_from_slice(&h.src.to_le_bytes());
                    reply.extend_from_slice(&destination.to_le_bytes());
                    reply.push(cost.saturating_add(1));
                    reply.extend_from_slice(&virtual_device.unwrap_or(self.ieee).to_le_bytes());
                    self.route_replies += 1;
                    self.log(format!(
                        "answers route request {id} for 0x{destination:04x}"
                    ));
                    self.send_nwk(COORDINATOR, NWK_CMD, &reply, now);
                    self.persist();
                } else if h.radius > 1 {
                    let mut request = p.to_vec();
                    request[5] = cost.saturating_add(1);
                    self.rebroadcast(h, &request, now);
                }
            }
            // A many-to-one route request from the concentrator: a router owes it a route
            // record and passes the request on to its own children once.
            Some(&NWK_CMD_ROUTE_REQUEST)
                if h.src == COORDINATOR && p.get(1).is_some_and(|o| o & 0x18 != 0) =>
            {
                if !self.kind.rx_on() {
                    return;
                }
                self.route_record_due = true;
                let fresh = !self.relayed.contains(&(h.src, h.seq));
                if fresh && !self.children.is_empty() && h.radius > 1 {
                    if self.relayed.len() >= RELAYED_MAX {
                        self.relayed.pop_front();
                    }
                    self.relayed.push_back((h.src, h.seq));
                    let mut request = p.to_vec();
                    if let Some(cost) = request.get_mut(5) {
                        *cost = cost.saturating_add(1);
                    }
                    self.rebroadcast(h, &request, now);
                }
            }
            _ => {}
        }
    }

    /// Rebroadcast another device's NWK command, secured with this device's own identity.
    fn rebroadcast(&mut self, h: &NwkHeader, payload: &[u8], now: u64) {
        let Some(net) = self.net.clone() else { return };
        let header = NwkHeader {
            radius: h.radius - 1,
            source_route: None,
            ..h.clone()
        }
        .encode();
        let Some(state) = self.net.as_mut() else {
            return;
        };
        let counter = state.nwk_counter;
        state.nwk_counter = counter.wrapping_add(1);
        let aux = Aux {
            control: NWK_SEC_CONTROL,
            counter,
            src: Some(self.ieee),
            key_seq: Some(net.key_seq),
        };
        let frame = ccm_seal(&header, &aux, &net.nwk_key, self.ieee, payload);
        let mac = MacFrame::new(
            MAC_DATA,
            net.pan,
            MacAddr::Short(0xFFFF),
            MacAddr::Short(net.short),
            frame,
        );
        self.queue(now, net.channel, mac, TxTag::Plain);
    }

    fn on_aps(&mut self, nwk: &NwkHeader, bytes: &[u8], now: u64) {
        let Some((a, alen)) = ApsHeader::parse(bytes) else {
            return;
        };
        let mut key_id = None;
        let body = if a.secured() {
            let Some((aux, _)) = Aux::parse(&bytes[alen..]) else {
                return;
            };
            let link = self.current_link_key();
            let key = match aux.key_id() {
                0 => link,
                1 => match &self.net {
                    Some(n) => n.nwk_key,
                    None => return,
                },
                2 => key_transport_key(&link),
                _ => key_load_key(&link),
            };
            let fallback = nwk.src_ieee.or_else(|| {
                self.net
                    .as_ref()
                    .filter(|_| nwk.src == COORDINATOR)
                    .map(|n| n.tc_ieee)
            });
            let Some((_, plain)) = ccm_open(bytes, alen, &key, fallback) else {
                self.log(format!("APS MIC check failed (key id {})", aux.key_id()));
                return;
            };
            key_id = Some(aux.key_id());
            plain
        } else {
            bytes[alen..].to_vec()
        };
        let nwk_secured = nwk.secured();
        match (a.frame_type(), a.fragment) {
            (1, _) => self.on_aps_command(nwk, &body, key_id, now),
            (0, Some((fragmentation, block, _))) if nwk_secured => {
                self.on_fragment(nwk, &a, fragmentation, block, body, now)
            }
            (0, None) if nwk_secured => self.on_aps_data(nwk, &a, &body, now),
            (2, Some((_, block, Some(acknowledged)))) => {
                self.on_fragment_ack(&a, block, acknowledged, now)
            }
            _ => {}
        }
    }

    // ----- APS fragmentation (window of one block) -----

    /// A block of a fragmented transfer: acknowledged, kept, and once every block arrived
    /// handled as one frame.
    fn on_fragment(
        &mut self,
        nwk: &NwkHeader,
        a: &ApsHeader,
        fragmentation: u8,
        block: u8,
        body: Vec<u8>,
        now: u64,
    ) {
        if a.delivery() != 0 || !a.ack_req() {
            return;
        }
        let number = if fragmentation == 1 { 0 } else { block };
        let mut ack = vec![0x02 | 0x80, a.src_ep];
        ack.extend_from_slice(&a.cluster.to_le_bytes());
        ack.extend_from_slice(&a.profile.to_le_bytes());
        ack.push(a.dst_ep.unwrap_or(0));
        ack.push(a.counter);
        ack.extend_from_slice(&[fragmentation, number, 0x01]);
        self.send_nwk(nwk.src, NWK_DATA, &ack, now);
        self.reassemblies.retain(|r| r.expires > now);
        let index = match self
            .reassemblies
            .iter()
            .position(|r| r.src == nwk.src && r.counter == a.counter)
        {
            Some(index) => index,
            None if fragmentation == 1
                && block >= 2
                && self.reassemblies.len() < FRAGMENTS_IN_MAX =>
            {
                self.reassemblies.push(Reassembly {
                    src: nwk.src,
                    counter: a.counter,
                    header: a.clone(),
                    blocks: vec![None; usize::from(block)],
                    expires: now + 10_000,
                });
                self.reassemblies.len() - 1
            }
            None => return,
        };
        let r = &mut self.reassemblies[index];
        if let Some(slot) = r.blocks.get_mut(usize::from(number)) {
            *slot = Some(body);
            r.expires = now + 10_000;
        }
        if r.blocks.iter().any(Option::is_none) {
            return;
        }
        let r = self.reassemblies.remove(index);
        let payload: Vec<u8> = r.blocks.into_iter().flatten().flatten().collect();
        self.log(format!(
            "reassembled a {}-byte fragmented transfer",
            payload.len()
        ));
        // The transfer was acknowledged block by block; the whole frame needs no further one.
        let mut header = r.header;
        header.fc &= !0xC0;
        header.fragment = None;
        self.on_aps_data(nwk, &header, &payload, now);
    }
    /// Send `payload` to `o.dst` in blocks, each acknowledged before the next.
    fn send_fragmented(&mut self, o: ApsOut, payload: &[u8], now: u64) {
        if self.fragmenting.is_some() {
            self.log("a fragmented transfer is still being sent; dropped");
            return;
        }
        let block = APS_ROOM - 2;
        let blocks = payload.len().div_ceil(block);
        if blocks > 255 {
            self.log("payload too long to fragment; dropped");
            return;
        }
        let counter = self.next_aps_counter();
        self.fragmenting = Some(Fragmenting {
            out: o,
            counter,
            payload: payload.to_vec(),
            blocks: blocks as u8,
            next: 0,
            retries: 0,
            deadline: now,
        });
        self.send_block(now);
    }
    fn send_block(&mut self, now: u64) {
        let Some(f) = self.fragmenting.as_mut() else {
            return;
        };
        f.deadline = now + FRAGMENT_ACK_WAIT_MS;
        let size = APS_ROOM - 2;
        let start = usize::from(f.next) * size;
        let end = (start + size).min(f.payload.len());
        let mut frame = vec![0x40 | 0x80, f.out.dst_ep];
        frame.extend_from_slice(&f.out.cluster.to_le_bytes());
        frame.extend_from_slice(&f.out.profile.to_le_bytes());
        frame.push(f.out.src_ep);
        frame.push(f.counter);
        if f.next == 0 {
            frame.extend_from_slice(&[1, f.blocks]);
        } else {
            frame.extend_from_slice(&[2, f.next]);
        }
        frame.extend_from_slice(&f.payload[start..end]);
        let dst = f.out.dst;
        self.send_nwk(dst, NWK_DATA, &frame, now);
    }
    /// An acknowledgement of the block being sent: the next one follows.
    fn on_fragment_ack(&mut self, a: &ApsHeader, block: u8, acknowledged: u8, now: u64) {
        let Some(f) = self.fragmenting.as_mut() else {
            return;
        };
        if f.counter != a.counter
            || f.next < block
            || f.next - block >= 8
            || acknowledged & (1 << (f.next - block)) == 0
        {
            return;
        }
        f.next += 1;
        f.retries = 0;
        if f.next >= f.blocks {
            let blocks = f.blocks;
            self.fragmenting = None;
            self.log(format!("sent a fragmented transfer of {blocks} blocks"));
            return;
        }
        self.send_block(now);
    }
    fn fragment_tick(&mut self, now: u64) {
        let Some(f) = self.fragmenting.as_mut() else {
            return;
        };
        if now < f.deadline {
            return;
        }
        if f.retries >= FRAGMENT_RETRIES {
            self.fragmenting = None;
            self.log("fragmented transfer not acknowledged; dropped");
            return;
        }
        f.retries += 1;
        self.send_block(now);
    }

    fn on_aps_command(&mut self, nwk: &NwkHeader, p: &[u8], key_id: Option<u8>, now: u64) {
        // A network key broadcast to every device is protected by the network key alone.
        let network_broadcast = key_id.is_none() && nwk.secured() && nwk.dst >= 0xFFF8;
        match p.first() {
            Some(&APS_CMD_TRANSPORT_KEY) => {
                if !matches!(key_id, Some(2 | 3)) && !network_broadcast {
                    self.log("transport key without key-transport security ignored");
                    return;
                }
                match p.get(1) {
                    Some(&KEY_TYPE_NETWORK) if p.len() >= 35 => {
                        let key: [u8; 16] = p[2..18].try_into().expect("16 bytes");
                        let seq = p[18];
                        let dst = le64(p, 19).unwrap_or(0);
                        let src = le64(p, 27).unwrap_or(0);
                        if (dst != self.ieee || network_broadcast) && dst != 0 {
                            return;
                        }
                        match self.join {
                            Join::AwaitKey { beacon, short, .. } if !network_broadcast => {
                                self.complete_join(beacon, short, key, seq, src, now);
                            }
                            // The next network key, kept until the switch.
                            Join::Joined => {
                                let Some(net) = self.net.as_mut() else { return };
                                if net.key_seq == seq || net.alt_key == Some((key, seq)) {
                                    return;
                                }
                                net.alt_key = Some((key, seq));
                                self.log(format!("received network key {seq}"));
                                self.persist();
                            }
                            _ => {}
                        }
                    }
                    Some(&KEY_TYPE_TC_LINK) if p.len() >= 34 => {
                        let key: [u8; 16] = p[2..18].try_into().expect("16 bytes");
                        let dst = le64(p, 18).unwrap_or(0);
                        if dst != self.ieee || !matches!(self.link, LinkKey::Requesting { .. }) {
                            return;
                        }
                        let Some(net) = self.net.as_mut() else { return };
                        net.tc_link_key = key;
                        self.log("received new TC link key; verifying");
                        let mut verify = vec![APS_CMD_VERIFY_KEY, KEY_TYPE_TC_LINK];
                        verify.extend_from_slice(&self.ieee.to_le_bytes());
                        verify.extend_from_slice(&hmac_mmo(&key, &[0x03]));
                        self.link = LinkKey::Verifying {
                            deadline: now + LINK_KEY_TIMEOUT_MS,
                        };
                        // The hash proves the key, so Verify-Key itself is not APS encrypted.
                        self.send_aps_command_plain(&verify, now);
                        self.persist();
                    }
                    _ => {}
                }
            }
            // Switch-Key: broadcast under the network key, or unicast under the link key.
            Some(&APS_CMD_SWITCH_KEY) if network_broadcast || key_id == Some(0) => {
                if let Some(&seq) = p.get(1) {
                    self.switch_key(seq);
                }
            }
            // Tunnels and removals reach a joined light only NWK-secured.
            Some(&APS_CMD_TUNNEL) if key_id.is_none() => self.deliver_tunnel(p, now),
            Some(&APS_CMD_REMOVE_DEVICE) if key_id == Some(0) => {
                if let Some(child) = le64(p, 1) {
                    self.children.retain(|(ieee, _)| *ieee != child);
                    self.log(format!("trust center refused child {}", eui(child)));
                }
            }
            Some(&APS_CMD_CONFIRM_KEY) => {
                if key_id != Some(0) || !matches!(self.link, LinkKey::Verifying { .. }) {
                    return;
                }
                let status = p.get(1).copied().unwrap_or(0xFF);
                if status == 0 {
                    self.log("TC link key verified");
                    self.link = LinkKey::Verified;
                    if let Some(n) = self.net.as_mut() {
                        n.link_key_verified = true;
                    }
                    self.persist();
                } else {
                    self.log(format!("confirm key status 0x{status:02x}"));
                    self.link = LinkKey::Failed;
                }
            }
            _ => {}
        }
    }

    fn on_aps_data(&mut self, nwk: &NwkHeader, a: &ApsHeader, body: &[u8], now: u64) {
        let unicast = a.delivery() == 0;
        if self.silent && unicast {
            return;
        }
        if a.ack_req() && unicast {
            let mut ack = vec![0x02, a.src_ep];
            ack.extend_from_slice(&a.cluster.to_le_bytes());
            ack.extend_from_slice(&a.profile.to_le_bytes());
            ack.push(a.dst_ep.unwrap_or(0));
            ack.push(a.counter);
            self.send_nwk(nwk.src, NWK_DATA, &ack, now);
        }
        if self.aps_seen.contains(&(nwk.src, a.counter)) {
            self.log(format!(
                "APS counter {} from 0x{:04x} seen before; acknowledged and dropped",
                a.counter, nwk.src
            ));
            return;
        }
        if self.aps_seen.len() >= APS_DEDUP_MAX {
            self.aps_seen.pop_front();
        }
        self.aps_seen.push_back((nwk.src, a.counter));
        // A Green Power sink records what reaches its Green Power endpoint: unicast,
        // broadcast and its groups.
        if a.profile == 0xA1E0
            && a.cluster == 0x0021
            && let Some(path) = &self.remote_sink
        {
            if a.dst_ep.is_none_or(|ep| ep == 242)
                && a.group.is_none_or(|g| self.groups.contains(&g))
            {
                let received = green_power_sink::Received {
                    source: nwk.src,
                    sequence: nwk.seq,
                    radius: nwk.radius,
                    counter: a.counter,
                    group: a.group,
                };
                let recorded =
                    green_power_sink::record(body, &received).and_then(|line| match line {
                        Some(line) => green_power_sink::append(path, &line),
                        None => Ok(()),
                    });
                if let Err(e) = recorded {
                    self.log(format!("Green Power frame not recorded: {e:#}"));
                }
            }
            return;
        }
        let ep = match (a.dst_ep, a.group) {
            (Some(ep), _) => ep,
            (None, Some(g)) if self.groups.contains(&g) => 1,
            _ => return,
        };
        match (ep, a.profile) {
            (0, 0) => self.on_zdo(nwk.src, a.cluster, body, unicast, now),
            (242, 0xA1E0) if a.cluster == 0x0021 => self.on_green_power(body, now),
            (1 | 0xFF, HA_PROFILE) => self.on_zcl(
                ZclIn {
                    src: nwk.src,
                    src_ep: a.src_ep,
                    cluster: a.cluster,
                    unicast,
                },
                body,
                now,
            ),
            _ => {}
        }
    }

    /// The sink's Green Power broadcast reaches the switch through this proxy: frames the
    /// switch sends go on the air (the coordinator hears them), and this light tunnels its
    /// own notifications to the coordinator's Green Power endpoint.
    fn on_green_power(&mut self, body: &[u8], now: u64) {
        let Some(mut fixture) = self.green_power.take() else {
            return;
        };
        let deliveries = fixture.broadcast(body, self.cfg.green_power.as_deref());
        self.green_power = Some(fixture);
        let deliveries = match deliveries {
            Ok(d) => d,
            Err(e) => {
                self.log(format!("Green Power broadcast refused: {e:#}"));
                return;
            }
        };
        for delivery in deliveries {
            match delivery {
                green_power_fixture::Delivery::Direct(d) => {
                    let Some(channel) = self.net.as_ref().map(|n| n.channel) else {
                        continue;
                    };
                    let mut frame = MacFrame::new(
                        MAC_DATA,
                        0xFFFF,
                        MacAddr::Short(0xFFFF),
                        MacAddr::None,
                        green_power_fixture::gpdf(&d),
                    );
                    // The GPD's own MAC sequence number, which unprotected frames repeat.
                    frame.seq = d.counter as u8;
                    self.outbox.push_back(Tx {
                        due: now,
                        channel,
                        psdu: frame.encode(),
                        tag: TxTag::Plain,
                    });
                }
                green_power_fixture::Delivery::Tunneled(zcl) => self.send_aps_data(
                    ApsOut {
                        dst: COORDINATOR,
                        dst_ep: 242,
                        cluster: 0x0021,
                        profile: 0xA1E0,
                        src_ep: 242,
                    },
                    &zcl,
                    now,
                ),
            }
        }
    }

    // ----- ZDO -----

    fn node_descriptor(&self) -> Vec<u8> {
        let mut d = vec![self.kind.logical_type(), 0x40, self.kind.capability()];
        d.extend_from_slice(&0x0000u16.to_le_bytes());
        d.push(0x52);
        d.extend_from_slice(&0x0052u16.to_le_bytes());
        d.extend_from_slice(&(22u16 << 9).to_le_bytes());
        d.extend_from_slice(&0x0052u16.to_le_bytes());
        d.push(0x00);
        d
    }

    fn simple_descriptor(&self) -> Vec<u8> {
        let mut d = vec![1];
        d.extend_from_slice(&HA_PROFILE.to_le_bytes());
        d.extend_from_slice(&self.kind.device_id().to_le_bytes());
        d.push(1);
        let clusters = self.clusters();
        d.push(clusters.len() as u8);
        for c in clusters {
            d.extend_from_slice(&c.to_le_bytes());
        }
        if self.ota_client() {
            d.push(1);
            d.extend_from_slice(&OTA.to_le_bytes());
        } else {
            d.push(0);
        }
        d
    }
    /// Whether this peer is the OTA Upgrade client: the first device, a light or a sleepy
    /// sensor, when enabled.
    fn ota_client(&self) -> bool {
        self.cfg.ota_client && matches!(self.kind, Kind::Light | Kind::Sensor) && self.index == 0
    }
    /// Repeat the OTA client's request when its answer did not arrive in time, a bounded
    /// number of times; then the client gives the download up.
    fn ota_tick(&mut self, now: u64) {
        let Some(waiting) = self.ota_waiting.as_mut().filter(|w| now >= w.due) else {
            return;
        };
        if waiting.repeats == OTA_REPEATS {
            self.ota_waiting = None;
            self.log("OTA client gives the download up");
            return;
        }
        waiting.repeats += 1;
        waiting.due = now + OTA_REPEAT_MS;
        let (to, frame) = (waiting.to, waiting.frame.clone());
        self.log("OTA client repeats its request");
        self.send_aps_data(to, &frame, now);
        self.sleepy_listen(now);
    }

    // ----- sleepy OTA client (`--sleepy-ota`) -----

    fn sleepy_client(&self) -> bool {
        self.cfg.sleepy_ota.is_some() && self.ota_client()
    }
    /// Whether the device polls its parent now: always until it fell asleep, then only after
    /// a transmission and while it fast polls.
    fn polls(&self, now: u64) -> bool {
        !self.sleepy_client()
            || self.sleepy.next_wake.is_none()
            || now < self.sleepy.listen_until
            || now < self.sleepy.fast_poll_until
    }
    /// It just transmitted: it polls its parent for its answers.
    fn sleepy_listen(&mut self, now: u64) {
        if self.sleepy_client() && self.sleepy.next_wake.is_some() {
            self.sleepy.listen_until = now + sleepy_ota::LISTEN_MS;
            self.next_poll = now + SLEEPY_FIRST_POLL_MS;
        }
    }
    /// A due wake: a temperature report or a check-in, then it polls.
    fn sleepy_tick(&mut self, now: u64) {
        let Some(at) = self.sleepy.next_wake.filter(|at| now >= *at) else {
            return;
        };
        let Some((wake, period, log)) = self.cfg.sleepy_ota.clone() else {
            return;
        };
        let mut next = at + period;
        while next <= now {
            next += period;
        }
        self.sleepy.next_wake = Some(next);
        self.sleepy.temperature = self.sleepy.temperature.wrapping_add(1);
        let seq = self.next_zcl_seq();
        match wake.frame(&log, seq, self.sleepy.temperature) {
            Ok((cluster, zcl)) => self.send_aps_data(
                ApsOut {
                    dst: COORDINATOR,
                    dst_ep: 1,
                    cluster,
                    profile: HA_PROFILE,
                    src_ep: 1,
                },
                &zcl,
                now,
            ),
            Err(error) => self.log(format!("sleepy OTA log: {error:#}")),
        }
        self.sleepy_listen(now);
    }
    /// A Poll Control frame from the coordinator: a check-in answer or Fast Poll Stop.
    fn sleepy_poll_control(&mut self, p: &[u8], now: u64) {
        let Some((_, _, log)) = &self.cfg.sleepy_ota else {
            return;
        };
        match sleepy_ota::poll_control(log, p, now < self.sleepy.fast_poll_until) {
            Ok(Some(ms)) => self.sleepy.fast_poll_until = now + ms,
            Ok(None) => {}
            Err(error) => self.log(format!("sleepy OTA log: {error:#}")),
        }
    }
    /// An OTA frame reached the sleepy client: the first Image Notify finds it asleep, a later
    /// one is collected; Upgrade End Response restarts it, which ends its fast polling.
    /// Returns false for a frame it missed.
    fn sleepy_ota_frame(&mut self, p: &[u8], now: u64) -> bool {
        let Some((_, period, log)) = &self.cfg.sleepy_ota else {
            return true;
        };
        let missed = self.sleepy.next_wake.is_none() && sleepy_ota::image_notify(p);
        let line = if missed {
            self.sleepy.next_wake = Some(now + period);
            "asleep: Image Notify missed"
        } else if sleepy_ota::image_notify(p) {
            "collected Image Notify"
        } else if p.get(2) == Some(&0x07) {
            self.sleepy.fast_poll_until = now;
            "restarted"
        } else {
            return true;
        };
        if let Err(error) = sleepy_ota::note(log, line) {
            self.log(format!("sleepy OTA log: {error:#}"));
        }
        !missed
    }

    /// The input clusters of endpoint 1: those of its kind, and Analog Value on lights that
    /// serve it.
    fn clusters(&self) -> Vec<u16> {
        let mut clusters = self.kind.clusters().to_vec();
        if self.cfg.analog_value && self.kind == Kind::Light {
            clusters.push(ANALOG_VALUE);
        }
        clusters
    }
    fn has_cluster(&self, cluster: u16) -> bool {
        self.clusters().contains(&cluster)
    }

    fn binding_record(&self, b: &Binding) -> Vec<u8> {
        let mut r = self.ieee.to_le_bytes().to_vec();
        r.push(b.src_ep);
        r.extend_from_slice(&b.cluster.to_le_bytes());
        match b.dst {
            BindDst::Group(g) => {
                r.push(0x01);
                r.extend_from_slice(&g.to_le_bytes());
            }
            BindDst::Ext(e, ep) => {
                r.push(0x03);
                r.extend_from_slice(&e.to_le_bytes());
                r.push(ep);
            }
        }
        r
    }

    fn parse_bind(&self, p: &[u8]) -> Result<Binding, u8> {
        let src = le64(p, 1).ok_or(0x80u8)?;
        let src_ep = *p.get(9).ok_or(0x80u8)?;
        let cluster = le16(p, 10).ok_or(0x80u8)?;
        let dst = match p.get(12) {
            Some(0x01) => BindDst::Group(le16(p, 13).ok_or(0x80u8)?),
            Some(0x03) => BindDst::Ext(le64(p, 13).ok_or(0x80u8)?, *p.get(21).ok_or(0x80u8)?),
            _ => return Err(0x80),
        };
        if src != self.ieee {
            return Err(0x84);
        }
        if src_ep != 1 {
            return Err(0x82);
        }
        Ok(Binding {
            src_ep,
            cluster,
            dst,
        })
    }

    fn on_zdo(&mut self, src: u16, cluster: u16, p: &[u8], unicast: bool, now: u64) {
        if cluster == 0x8000
            && src == COORDINATOR
            && let Some(&sequence) = p.first()
        {
            self.probe_answered(sequence);
        }
        if cluster >= 0x8000 || p.is_empty() || self.quiet {
            return;
        }
        // Another device's announcement: remembered, as a test observes what this device
        // heard (in-range devices hear each other only through relays).
        if cluster == 0x0013 {
            if let Some(ieee) = le64(p, 3).filter(|i| *i != self.ieee) {
                self.announcements.retain(|i| *i != ieee);
                if self.announcements.len() >= 8 {
                    self.announcements.pop_front();
                }
                self.announcements.push_back(ieee);
                self.announcements_heard += 1;
                self.persist();
            }
            return;
        }
        let Some(me) = self.short() else { return };
        let mut r = vec![p[0]];
        let interest_ok = le16(p, 1) == Some(me);
        let mut leave_after = false;
        let mut rejoin_after = false;
        match cluster {
            0x0000 => {
                if le64(p, 1) != Some(self.ieee) {
                    return;
                }
                r.push(0);
                r.extend_from_slice(&self.ieee.to_le_bytes());
                r.extend_from_slice(&me.to_le_bytes());
                if p.get(9) == Some(&1) {
                    r.push(0);
                }
            }
            0x0001 => {
                if !interest_ok {
                    if !unicast {
                        return;
                    }
                    r.push(0x81);
                } else {
                    r.push(0);
                    r.extend_from_slice(&self.ieee.to_le_bytes());
                    r.extend_from_slice(&me.to_le_bytes());
                    if p.get(3) == Some(&1) {
                        r.push(0);
                    }
                }
            }
            0x0002 | 0x0005 if !interest_ok => {
                r.push(0x81);
                r.extend_from_slice(&le16(p, 1).unwrap_or(0xFFFF).to_le_bytes());
            }
            0x0002 => {
                r.push(0);
                r.extend_from_slice(&me.to_le_bytes());
                r.extend(self.node_descriptor());
            }
            0x0005 => {
                r.extend_from_slice(&[0]);
                r.extend_from_slice(&me.to_le_bytes());
                // Lights also list the Green Power endpoint 242, as Z-Stack routers do.
                if self.kind.rx_on() {
                    r.extend_from_slice(&[2, 1, 242]);
                } else {
                    r.extend_from_slice(&[1, 1]);
                }
            }
            0x0004 => {
                let ep = p.get(3).copied().unwrap_or(0);
                if !interest_ok {
                    r.push(0x81);
                } else if ep == 1 {
                    r.push(0);
                } else if ep == 0 || ep > 240 {
                    r.push(0x82);
                } else {
                    r.push(0x83);
                }
                r.extend_from_slice(&le16(p, 1).unwrap_or(0xFFFF).to_le_bytes());
                if r[1] == 0 {
                    let d = self.simple_descriptor();
                    r.push(d.len() as u8);
                    r.extend(d);
                } else {
                    r.push(0);
                }
            }
            0x0021 => match self.parse_bind(p) {
                Ok(b) if self.bindings.contains(&b) => r.push(0),
                Ok(_) if self.bindings.len() >= BINDINGS_MAX => r.push(0x8C),
                Ok(b) => {
                    self.bindings.push(b);
                    self.log(format!("bound cluster 0x{:04x}", b.cluster));
                    self.persist();
                    r.push(0);
                }
                Err(status) => r.push(status),
            },
            0x0022 => match self.parse_bind(p) {
                Ok(b) if self.bindings.contains(&b) => {
                    self.bindings.retain(|x| *x != b);
                    self.persist();
                    r.push(0);
                }
                Ok(_) => r.push(0x88),
                Err(status) => r.push(status),
            },
            0x0031 => {
                // A router that joined the coordinator lists it as its parent, as routers do:
                // the trust center at address 0, a coordinator with its receiver on.
                let start = p.get(1).copied().unwrap_or(0);
                let parent = self
                    .net
                    .as_ref()
                    .filter(|n| n.parent == 0 && self.kind.rx_on())
                    .map(|n| (n.ext_pan, n.tc_ieee));
                r.extend_from_slice(&[0, u8::from(parent.is_some()), start]);
                match parent.filter(|_| start == 0) {
                    Some((ext_pan, coordinator)) => {
                        r.push(1);
                        r.extend_from_slice(&ext_pan.to_le_bytes());
                        r.extend_from_slice(&coordinator.to_le_bytes());
                        r.extend_from_slice(&0u16.to_le_bytes());
                        // Coordinator, receiver on when idle, parent; permit joining unknown;
                        // depth 0; LQI.
                        r.extend_from_slice(&[0x04, 0x02, 0, 200]);
                    }
                    None => r.push(0),
                }
            }
            0x0033 => {
                let start = usize::from(p.get(1).copied().unwrap_or(0));
                let total = self.bindings.len();
                let list: Vec<Binding> =
                    self.bindings.iter().skip(start).take(3).copied().collect();
                r.extend_from_slice(&[0, total as u8, start as u8, list.len() as u8]);
                for b in &list {
                    r.extend(self.binding_record(b));
                }
            }
            0x0034 => {
                let target = le64(p, 1);
                if target == Some(self.ieee) || target == Some(0) {
                    r.push(0);
                    leave_after = true;
                    rejoin_after = p.get(9).is_some_and(|flags| flags & 0x80 != 0);
                } else {
                    r.push(0x81);
                }
            }
            0x0036 => {
                // Mgmt_Permit_Joining_req: a light opens its own window, by unicast or
                // broadcast; only a unicast is answered.
                if self.kind.rx_on() {
                    let seconds = u64::from(p.get(1).copied().unwrap_or(0));
                    self.permit_until = now + seconds * 1_000;
                    self.log(format!("pairing window {seconds} s"));
                }
                if !unicast {
                    return;
                }
                r.push(0);
            }
            0x0038 => {
                let (Some(mask), Some(&duration)) = (le32(p, 1), p.get(5)) else {
                    return;
                };
                if duration == 0xFE {
                    if let Some(ch) = (11..=26u8).find(|c| mask & (1 << c) != 0)
                        && let Some(n) = self.net.as_mut()
                    {
                        n.channel = ch;
                        self.log(format!("moved to channel {ch}"));
                        self.persist();
                    }
                    return;
                }
                if !unicast {
                    return;
                }
                r.push(0x84);
            }
            _ => {
                if !unicast {
                    return;
                }
                r.push(0x84);
            }
        }
        self.send_aps_data(
            ApsOut {
                dst: src,
                dst_ep: 0,
                cluster: cluster | 0x8000,
                profile: 0,
                src_ep: 0,
            },
            &r,
            now,
        );
        if rejoin_after {
            self.rejoin(now);
        } else if leave_after {
            self.leave(now, "Mgmt_Leave_req");
        }
    }

    // ----- ZCL -----

    fn attribute(&self, cluster: u16, id: u16) -> Option<(u8, Vec<u8>)> {
        if !self.has_cluster(cluster) {
            return None;
        }
        let u16v = |v: u16| v.to_le_bytes().to_vec();
        Some(match (cluster, id) {
            (_, 0xFFFD) => (0x21, u16v(if cluster == 0x0000 { 3 } else { 1 })),
            (0x0000, 0x0000) => (0x20, vec![8]),
            (0x0000, 0x0004) => zcl_string("zeesm"),
            (0x0000, 0x0005) => zcl_string(self.kind.model()),
            (0x0000, 0x0007) => (0x30, vec![if self.kind.rx_on() { 1 } else { 3 }]),
            (0x0001, 0x0021) => (0x20, vec![200]),
            (0x0003, 0x0000) => (0x21, u16v(0)),
            (0x0004, 0x0000) => (0x18, vec![0]),
            (0x0005, 0x0000 | 0x0001) => (0x20, vec![0]),
            (0x0005, 0x0002) => (0x21, u16v(0)),
            (0x0005, 0x0003) => (0x10, vec![0]),
            (0x0005, 0x0004) => (0x18, vec![0]),
            (0x0006, 0x0000) => (0x10, vec![u8::from(self.on)]),
            (0x0402, 0x0000) => (0x29, 2150i16.to_le_bytes().to_vec()),
            (0x0402, 0x0001) => (0x29, (-4000i16).to_le_bytes().to_vec()),
            (0x0402, 0x0002) => (0x29, 12500i16.to_le_bytes().to_vec()),
            // Analog Value: out of service, present value, status flags, description.
            (ANALOG_VALUE, 0x0051) => (0x10, vec![0]),
            (ANALOG_VALUE, 0x0055) => (0x39, 0f32.to_le_bytes().to_vec()),
            (ANALOG_VALUE, 0x006F) => (0x18, vec![0]),
            (ANALOG_VALUE, DESCRIPTION) => zcl_string(&self.description),
            _ => return None,
        })
    }

    fn reportable(cluster: u16, attr: u16) -> bool {
        matches!(
            (cluster, attr),
            (0x0006, 0) | (0x0001, 0x0021) | (0x0402, 0)
        )
    }

    fn report(&mut self, cluster: u16, attr: u16, now: u64) {
        let Some((dtype, value)) = self.attribute(cluster, attr) else {
            return;
        };
        let seq = self.next_zcl_seq();
        let mut z = vec![0x18, seq, 0x0A];
        z.extend_from_slice(&attr.to_le_bytes());
        z.push(dtype);
        z.extend(value);
        self.send_aps_data(
            ApsOut {
                dst: COORDINATOR,
                dst_ep: 1,
                cluster,
                profile: HA_PROFILE,
                src_ep: 1,
            },
            &z,
            now,
        );
    }

    fn next_zcl_seq(&mut self) -> u8 {
        let s = self.zcl_seq;
        self.zcl_seq = s.wrapping_add(1);
        s
    }

    fn zcl_reply(&mut self, req: &ZclIn, fc: u8, seq: u8, cmd: u8, body: &[u8], now: u64) {
        let mut z = vec![fc, seq, cmd];
        z.extend_from_slice(body);
        self.send_aps_data(
            ApsOut {
                dst: req.src,
                dst_ep: req.src_ep,
                cluster: req.cluster,
                profile: HA_PROFILE,
                src_ep: 1,
            },
            &z,
            now,
        );
    }

    fn on_zcl(&mut self, req: ZclIn, p: &[u8], now: u64) {
        // The coordinator's OTA server frames go to the client fixture, which answers with the
        // device's next requests; a frame it cannot read gets no answer, as on a device.
        if req.cluster == OTA && self.ota_client() {
            if self.sleepy_client() && !self.sleepy_ota_frame(p, now) {
                return;
            }
            match self
                .ota
                .react(p, "normal", self.cfg.ota_received.as_deref())
            {
                Ok(frames) => {
                    let to = ApsOut {
                        dst: req.src,
                        dst_ep: req.src_ep,
                        cluster: OTA,
                        profile: HA_PROFILE,
                        src_ep: 1,
                    };
                    // The client took the gateway's frame; its next request, if any, waits for
                    // its own answer. A frame it refused (a late repeat) changes nothing.
                    self.ota_waiting = None;
                    for frame in frames {
                        self.send_aps_data(to, &frame, now);
                        self.sleepy_listen(now);
                        self.ota_waiting = Some(OtaRequest {
                            to,
                            frame,
                            due: now + OTA_REPEAT_MS,
                            repeats: 0,
                        });
                    }
                }
                Err(error) => self.log(format!("OTA frame refused: {error:#}")),
            }
            return;
        }
        if req.cluster == POLL_CONTROL && self.sleepy_client() {
            return self.sleepy_poll_control(p, now);
        }
        let Some(&fc) = p.first() else { return };
        let manufacturer = fc & 0x04 != 0;
        let off = if manufacturer { 5 } else { 3 };
        if p.len() < off || fc & 0x08 != 0 {
            return;
        }
        let seq = p[off - 2];
        let cmd = p[off - 1];
        let body = &p[off..];
        let disable_default = fc & 0x10 != 0;
        let cluster_specific = fc & 0x03 == 1;
        let default_rsp = |peer: &mut Peer, status: u8| {
            if req.unicast && (status != 0 || !disable_default) {
                peer.zcl_reply(&req, 0x18, seq, 0x0B, &[cmd, status], now);
            }
        };
        if !self.has_cluster(req.cluster) {
            return default_rsp(self, 0xC3);
        }
        if manufacturer || (fc & 0x03) > 1 {
            return default_rsp(self, 0x81);
        }
        if !cluster_specific {
            match cmd {
                0x00 => {
                    let mut r = Vec::new();
                    for id in body
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    {
                        r.extend_from_slice(&id.to_le_bytes());
                        match self.attribute(req.cluster, id) {
                            Some((t, v)) => {
                                r.push(0);
                                r.push(t);
                                r.extend(v);
                            }
                            None => r.push(0x86),
                        }
                    }
                    self.zcl_reply(&req, 0x18, seq, 0x01, &r, now);
                }
                0x02 => {
                    let mut r = Vec::new();
                    let mut i = 0;
                    while let (Some(id), Some(&t)) = (le16(body, i), body.get(i + 2)) {
                        let size = match t {
                            0x41 | 0x42 => body.get(i + 3).map(|l| usize::from(*l) + 1),
                            0x10 | 0x18 | 0x20 | 0x28 | 0x30 => Some(1),
                            0x19 | 0x21 | 0x29 | 0x31 | 0x38 => Some(2),
                            _ => zcl_change_size(t),
                        };
                        let Some(size) = size else { break };
                        // The Analog Value description is writable; other attributes are not.
                        if (req.cluster, id, t) == (ANALOG_VALUE, DESCRIPTION, 0x42)
                            && let Some(text) = body.get(i + 4..i + 3 + size)
                        {
                            self.description = String::from_utf8_lossy(text).into_owned();
                            self.log(format!(
                                "description written ({} bytes)",
                                self.description.len()
                            ));
                            self.persist();
                            i += 3 + size;
                            continue;
                        }
                        let status = if self.attribute(req.cluster, id).is_some() {
                            0x88
                        } else {
                            0x86
                        };
                        r.push(status);
                        r.extend_from_slice(&id.to_le_bytes());
                        i += 3 + size;
                    }
                    // Only failed attributes are listed; all written is one success status.
                    if r.is_empty() {
                        r.push(0);
                    }
                    self.zcl_reply(&req, 0x18, seq, 0x04, &r, now);
                }
                0x06 => {
                    let r = self.configure_reporting(req.cluster, body);
                    self.persist();
                    self.zcl_reply(&req, 0x18, seq, 0x07, &r, now);
                }
                0x08 => {
                    let r = self.read_reporting(req.cluster, body);
                    self.zcl_reply(&req, 0x18, seq, 0x09, &r, now);
                }
                0x0B => {}
                _ => default_rsp(self, 0x81),
            }
            return;
        }
        match (req.cluster, cmd) {
            (0x0006, 0x00..=0x02 | 0x40..=0x42) => {
                let on = match cmd {
                    0x00 | 0x40 => false,
                    0x01 | 0x41 | 0x42 => true,
                    _ => !self.on,
                };
                self.on = on;
                self.log(format!("on/off set to {}", if on { "on" } else { "off" }));
                default_rsp(self, 0);
                self.report(0x0006, 0x0000, now);
                self.persist();
            }
            (0x0003, 0x00) => default_rsp(self, 0),
            (0x0004, 0x00 | 0x03) => {
                let Some(group) = le16(body, 0) else {
                    return default_rsp(self, 0x80);
                };
                let status = if cmd == 0x00 {
                    if self.groups.contains(&group) {
                        0x8A
                    } else if self.groups.len() >= GROUPS_MAX {
                        0x89
                    } else {
                        self.groups.push(group);
                        self.log(format!("added to group 0x{group:04x}"));
                        0
                    }
                } else if self.groups.contains(&group) {
                    self.groups.retain(|g| *g != group);
                    self.scenes.retain(|scene| scene.group != group);
                    0
                } else {
                    0x8B
                };
                self.persist();
                if req.unicast {
                    let mut r = vec![status];
                    r.extend_from_slice(&group.to_le_bytes());
                    self.zcl_reply(&req, 0x19, seq, cmd, &r, now);
                }
            }
            (0x0004, 0x01) => {
                let Some(group) = le16(body, 0) else {
                    return default_rsp(self, 0x80);
                };
                let status = if self.groups.contains(&group) {
                    0
                } else {
                    0x8B
                };
                let mut r = vec![status];
                r.extend_from_slice(&group.to_le_bytes());
                if status == 0 {
                    r.push(0);
                }
                if req.unicast {
                    self.zcl_reply(&req, 0x19, seq, 0x01, &r, now);
                }
            }
            (0x0004, 0x02) => {
                let count = usize::from(body.first().copied().unwrap_or(0));
                let asked: Vec<u16> = body
                    .get(1..)
                    .unwrap_or_default()
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .take(count)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                let list: Vec<u16> = self
                    .groups
                    .iter()
                    .copied()
                    .filter(|g| asked.is_empty() || asked.contains(g))
                    .collect();
                if req.unicast {
                    let mut r = vec![(GROUPS_MAX - self.groups.len()) as u8, list.len() as u8];
                    for g in list {
                        r.extend_from_slice(&g.to_le_bytes());
                    }
                    self.zcl_reply(&req, 0x19, seq, 0x02, &r, now);
                }
            }
            (0x0004, 0x04) => {
                let groups = std::mem::take(&mut self.groups);
                self.scenes.retain(|scene| !groups.contains(&scene.group));
                self.persist();
                default_rsp(self, 0);
            }
            // A light that implements neither add command (`--scene-add-unsupported`).
            (0x0005, 0x00 | 0x40) if self.scene_add_unsupported => default_rsp(self, 0x81),
            (0x0005, _) => self.on_scenes(&req, seq, cmd, body, now),
            _ => default_rsp(self, 0x81),
        }
    }

    /// The Scenes cluster server (ZCL8 3.7.2.4): Add, View, Remove, Remove All, Store and
    /// Recall Scene, and Enhanced Add Scene. A scene is stored only in a group the light
    /// belongs to; storing keeps the extension sets as sent and never changes the light.
    fn on_scenes(&mut self, req: &ZclIn, seq: u8, cmd: u8, body: &[u8], now: u64) {
        let reply = |peer: &mut Peer, payload: &[u8]| {
            if req.unicast {
                peer.zcl_reply(req, 0x19, seq, cmd, payload, now);
            }
        };
        let Some(group) = le16(body, 0) else {
            if req.unicast {
                self.zcl_reply(req, 0x18, seq, 0x0B, &[cmd, 0x80], now);
            }
            return;
        };
        let member = group == 0 || self.groups.contains(&group);
        let mut key = group.to_le_bytes().to_vec();
        if cmd == 0x03 {
            let status = if member {
                self.scenes.retain(|scene| scene.group != group);
                self.persist();
                0
            } else {
                0x85
            };
            let mut r = vec![status];
            r.extend(key);
            return reply(self, &r);
        }
        let Some(&id) = body.get(2) else {
            if req.unicast {
                self.zcl_reply(req, 0x18, seq, 0x0B, &[cmd, 0x80], now);
            }
            return;
        };
        key.push(id);
        let found = self
            .scenes
            .iter()
            .position(|scene| scene.group == group && scene.id == id);
        let store = |peer: &mut Peer, scene: StoredScene| -> u8 {
            if !member {
                return 0x85;
            }
            match found {
                Some(index) => peer.scenes[index] = scene,
                None if peer.scenes.len() >= SCENES_MAX => return 0x89,
                None => peer.scenes.push(scene),
            }
            peer.persist();
            0
        };
        match cmd {
            0x00 | 0x40 => {
                let (Some(transition), Some(&name)) = (le16(body, 3), body.get(5)) else {
                    return reply(self, &[0x80, key[0], key[1], id]);
                };
                let Some(extensions) = body.get(6 + usize::from(name)..) else {
                    return reply(self, &[0x80, key[0], key[1], id]);
                };
                let status = store(
                    self,
                    StoredScene {
                        group,
                        id,
                        transition,
                        extensions: extensions.to_vec(),
                    },
                );
                self.log(format!(
                    "scene {id} of group 0x{group:04x} added ({status:#04x})"
                ));
                let mut r = vec![status];
                r.extend(&key);
                reply(self, &r);
            }
            0x01 => {
                let mut r = match found.map(|index| self.scenes[index].clone()) {
                    Some(scene) => {
                        let mut r = vec![0];
                        r.extend(&key);
                        r.extend(scene.transition.to_le_bytes());
                        r.push(0);
                        r.extend(scene.extensions);
                        r
                    }
                    None => vec![if member { 0x8B } else { 0x85 }],
                };
                if r[0] != 0 {
                    r.extend(&key);
                }
                reply(self, &r);
            }
            0x02 => {
                let status = match found {
                    Some(index) => {
                        self.scenes.remove(index);
                        self.persist();
                        0
                    }
                    None if member => 0x8B,
                    None => 0x85,
                };
                let mut r = vec![status];
                r.extend(&key);
                reply(self, &r);
            }
            0x04 => {
                let status = store(
                    self,
                    StoredScene {
                        group,
                        id,
                        transition: 0,
                        extensions: vec![0x06, 0x00, 0x01, u8::from(self.on)],
                    },
                );
                self.log(format!(
                    "scene {id} of group 0x{group:04x} stored from state"
                ));
                let mut r = vec![status];
                r.extend(&key);
                reply(self, &r);
            }
            0x05 => {
                let Some(on) = found.and_then(|index| self.scenes[index].on()) else {
                    if req.unicast {
                        self.zcl_reply(req, 0x18, seq, 0x0B, &[cmd, 0x8B], now);
                    }
                    return;
                };
                self.on = on;
                self.log(format!("scene {id} recalled"));
                if req.unicast {
                    self.zcl_reply(req, 0x18, seq, 0x0B, &[cmd, 0], now);
                }
                self.report(0x0006, 0x0000, now);
                self.persist();
            }
            _ => {
                if req.unicast {
                    self.zcl_reply(req, 0x18, seq, 0x0B, &[cmd, 0x81], now);
                }
            }
        }
    }

    fn configure_reporting(&mut self, cluster: u16, body: &[u8]) -> Vec<u8> {
        let mut failures = Vec::new();
        let mut i = 0;
        while let (Some(&dir), Some(attr)) = (body.get(i), le16(body, i + 1)) {
            if dir == 1 {
                i += 5;
                continue;
            }
            let (Some(&dtype), Some(min), Some(max)) =
                (body.get(i + 3), le16(body, i + 4), le16(body, i + 6))
            else {
                break;
            };
            let change_len = zcl_change_size(dtype).unwrap_or(0);
            let Some(change_bytes) = body.get(i + 8..i + 8 + change_len) else {
                break;
            };
            i += 8 + change_len;
            let status = match self.attribute(cluster, attr) {
                None => 0x86,
                Some(_) if !Self::reportable(cluster, attr) => 0x8C,
                Some((t, _)) if t != dtype => 0x8D,
                Some(_) => 0,
            };
            if status == 0 {
                let mut change = [0u8; 8];
                change[..change_len].copy_from_slice(change_bytes);
                self.reporting
                    .retain(|r| !(r.cluster == cluster && r.attr == attr));
                self.reporting.push(ReportCfg {
                    cluster,
                    attr,
                    dtype,
                    min,
                    max,
                    change,
                });
            } else {
                failures.push(status);
                failures.push(dir);
                failures.extend_from_slice(&attr.to_le_bytes());
            }
        }
        if failures.is_empty() {
            vec![0]
        } else {
            failures
        }
    }

    fn read_reporting(&self, cluster: u16, body: &[u8]) -> Vec<u8> {
        let mut r = Vec::new();
        for rec in body.as_chunks::<3>().0 {
            let dir = rec[0];
            let attr = u16::from_le_bytes([rec[1], rec[2]]);
            let cfg = self
                .reporting
                .iter()
                .find(|c| c.cluster == cluster && c.attr == attr);
            let status = if self.attribute(cluster, attr).is_none() {
                0x86
            } else if dir == 1 {
                0
            } else if cfg.is_none() {
                0x8B
            } else {
                0
            };
            r.push(status);
            r.push(dir);
            r.extend_from_slice(&attr.to_le_bytes());
            if status != 0 {
                continue;
            }
            if dir == 1 {
                r.extend_from_slice(&0u16.to_le_bytes());
            } else if let Some(c) = cfg {
                r.push(c.dtype);
                r.extend_from_slice(&c.min.to_le_bytes());
                r.extend_from_slice(&c.max.to_le_bytes());
                r.extend_from_slice(&c.change[..zcl_change_size(c.dtype).unwrap_or(0)]);
            }
        }
        r
    }
}

// ---------------------------------------------------------------------------------------------
// Process
// ---------------------------------------------------------------------------------------------

#[derive(Parser)]
#[command(
    name = "zeesm-rcp-emulator",
    about = "Spinel RCP emulator with virtual Zigbee peers"
)]
struct Cli {
    /// Write the bound listen address to this file once listening, replacing it atomically,
    /// so a caller can listen on port 0 and learn the port without a selection race.
    #[arg(long)]
    ready_file: Option<std::path::PathBuf>,
    #[arg(long, default_value = "127.0.0.1:9096")]
    listen: SocketAddr,
    /// RCP EUI-64 (big-endian notation, as reported by Spinel HWADDR).
    #[arg(long, default_value = "00:12:4b:00:00:00:00:01", value_parser = parse_eui64)]
    hwaddr: u64,
    /// Comma-separated peer kinds: light, sensor, remote (a light beyond the coordinator's
    /// range that joins through a light).
    #[arg(long, default_value = "light,sensor")]
    devices: String,
    /// Seed for deterministic peer IEEE addresses.
    #[arg(long)]
    seed: Option<u64>,
    #[arg(long, default_value_t = 10_000, value_parser = clap::value_parser!(u64).range(100..))]
    report_interval_ms: u64,
    /// Peers request and verify a unique TC link key after joining.
    #[arg(long)]
    link_key_request: bool,
    /// Directory for persisted peer network state.
    #[arg(long)]
    state_dir: Option<PathBuf>,
    /// `EUI64:CODE`: the first device takes this IEEE address and joins only with the link
    /// key derived from this install code (hexadecimal, with its CRC).
    #[arg(long, value_parser = parse_install_code)]
    install_code: Option<InstallCodeArg>,
    /// The first light is a Green Power proxy for a switch (fixtures/green_power.rs) that
    /// answers the sink's broadcasts, which are recorded here.
    #[arg(long)]
    green_power: Option<PathBuf>,
    /// Joined sleepy sensors stop answering ZDO requests once the host reconnects, as a
    /// sleeping device misses requests sent while it sleeps; their reports continue.
    #[arg(long)]
    quiet_after_reconnect: bool,
    /// Joined sleepy sensors drop every unicast request once the host reconnects, with no
    /// APS acknowledgement and no answer, as a device out of reach; their reports continue.
    #[arg(long)]
    silent_after_reconnect: bool,
    /// Each joined light asks the coordinator for its address once and, after the host
    /// reconnects, repeats that frame unchanged; its state file records whether the
    /// coordinator answered the repetition (`replay`: `accepted` or `rejected`).
    #[arg(long)]
    replay_after_reconnect: bool,
    /// `CHANNEL:DBM,...`: the strongest signal an energy scan hears on these channels;
    /// others are quiet (-96 dBm).
    #[arg(long, value_parser = parse_energy)]
    energy_dbm: Option<Energy>,
    /// Lights also serve the Analog Value cluster with a writable description, long enough
    /// to need APS fragmentation in both directions.
    #[arg(long)]
    analog_value: bool,
    /// The End Device Timeout Request value (0-14) sleepy sensors send after joining.
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u8).range(0..=14))]
    timeout_request: u8,
    /// Joined lights send a NWK link status to their one-hop neighbors at this period in
    /// milliseconds, as Zigbee PRO routers do every 15 s; 0 (the default) never.
    #[arg(long, default_value_t = 0)]
    link_status_ms: u64,
    /// Joined lights drop every unicast request once the host reconnects, with no APS
    /// acknowledgement and no answer, as a router whose application does not answer; their
    /// link status continues.
    #[arg(long)]
    mute_lights_after_reconnect: bool,
    /// The first device, a light or a sleepy sensor, is also an OTA Upgrade client
    /// (fixtures/ota_reactive.rs); it repeats a request whose answer does not arrive within
    /// 3 s, at most five times, and then gives the download up.
    #[arg(long)]
    ota_client: bool,
    /// The first light implements neither Add Scene nor Enhanced Add Scene: it answers both
    /// with UNSUP_COMMAND and stores scenes only from its state with Store Scene.
    #[arg(long)]
    scene_add_unsupported: bool,
    /// Write the image bytes the OTA client received, for transfer integrity checks.
    #[arg(long)]
    ota_received: Option<PathBuf>,
    /// The OTA client, a sleepy sensor, is asleep when an update starts: it misses the first
    /// Image Notify and then wakes every `--sleepy-ota-period-ms` with a temperature report or
    /// a Poll Control check-in, polling its parent only after it transmits and while it fast
    /// polls (fixtures/sleepy_ota.rs). What it did goes to the sleepy OTA log.
    #[arg(long, value_parser = sleepy_ota::Wake::parse, requires_all = ["sleepy_ota_log", "ota_client"])]
    sleepy_ota: Option<sleepy_ota::Wake>,
    #[arg(long)]
    sleepy_ota_log: Option<PathBuf>,
    #[arg(long, default_value_t = 14_000)]
    sleepy_ota_period_ms: u64,
    /// Scripted events start when a test creates their cue file in the state directory,
    /// once every device joined: `address-conflict` (the first light takes the first
    /// sensor's address and announces it), `foreign-pan` (a beacon of another network using
    /// the host's PAN identifier is heard), `sensor-outage` (sleepy sensors go silent for
    /// `--sensor-outage-ms`) and `announce` (the first light announces itself again). Each
    /// plays once and its cue file is removed.
    #[arg(long, requires = "state_dir")]
    cues: bool,
    /// How long sleepy sensors stay silent (no polls, reports or reception) at the
    /// `sensor-outage` cue.
    #[arg(long, requires = "cues")]
    sensor_outage_ms: Option<u64>,
    /// A Touchlink light (fixtures/touchlink.rs) waits on this channel for Inter-PAN frames.
    #[arg(long, value_parser = clap::value_parser!(u8).range(11..=26))]
    touchlink_target: Option<u8>,
    /// Every Inter-PAN frame the light receives, and each radio channel move, is appended here.
    #[arg(long, requires = "touchlink_target")]
    touchlink_audit: Option<PathBuf>,
    /// The first light is a Green Power sink (fixtures/green_power_sink.rs) whose GPDs only
    /// the coordinator hears; the `gp-sink-pair`, `gp-sink-press`, `gp-sink-commission`,
    /// `gp-sink-table` and `gp-sink-remove` cues play its steps, and every Green Power
    /// frame the light receives is appended here.
    #[arg(long, requires = "cues", conflicts_with = "green_power")]
    green_power_sink: Option<PathBuf>,
    /// The first light is a Zigbee Direct Device serving one virtual device, which joins at
    /// the `zvd-join` cue; the light's state file records the keys the virtual device receives.
    #[arg(long, requires = "cues")]
    zigbee_direct: bool,
    /// The first sleepy sensor sends no periodic reports and never receives the coordinator's
    /// Poll Control Check-in Response: it acknowledges no frame carrying one, at the MAC layer
    /// or the APS layer, so the coordinator's delivery of that reply fails. At the
    /// `reply-flood` cue it sends one Check-in, then 100 Temperature Measurement reports
    /// (20.00 to 20.99 °C), each its own frame, eight every 10 ms tick.
    #[arg(long, requires = "cues")]
    reply_flood: bool,
    /// `normal`, `silent` (the light never answers) or `refuse-20` (the radio refuses
    /// channel 20).
    #[arg(long, default_value = "normal", value_parser = ["normal", "silent", "refuse-20"])]
    touchlink_mode: String,
}

/// Per-channel energy scan levels from the command line.
#[derive(Clone)]
struct Energy(Vec<(u8, i8)>);

fn parse_energy(s: &str) -> Result<Energy, String> {
    s.split(',')
        .map(|item| {
            let (channel, dbm) = item
                .split_once(':')
                .ok_or_else(|| format!("{item:?} is not CHANNEL:DBM"))?;
            let channel: u8 = channel.trim().parse().map_err(|e| format!("{e}"))?;
            let dbm: i8 = dbm.trim().parse().map_err(|e| format!("{e}"))?;
            if !(11..=26).contains(&channel) {
                return Err(format!("channel {channel} is not 11-26"));
            }
            Ok((channel, dbm))
        })
        .collect::<Result<_, _>>()
        .map(Energy)
}

fn build_peers(kinds: &[Kind], seed: u64, hwaddr: u64, cfg: &PeerConfig) -> Vec<Peer> {
    let mut rng = StdRng::seed_from_u64(seed);
    let mut used = vec![hwaddr];
    let mut peers = Vec::new();
    for (index, &kind) in kinds.iter().enumerate() {
        let ieee = loop {
            let v: u64 = rng.random();
            if v != 0 && v != u64::MAX && !used.contains(&v) {
                break v;
            }
        };
        used.push(ieee);
        let mut peer = Peer::new(index, kind, ieee, rng.random(), cfg.clone());
        if let Some(path) = peer.state_path()
            && path.exists()
        {
            match peer.load(&path) {
                Ok(()) => {
                    if peer.net.is_some() {
                        peer.log("restored joined state");
                    }
                    peer.persist();
                }
                Err(e) => peer.log(format!("ignoring state file: {e:#}")),
            }
        }
        peers.push(peer);
    }
    if cfg.green_power.is_some()
        && let Some(light) = peers.iter_mut().find(|p| p.kind == Kind::Light)
    {
        light.green_power = Some(Default::default());
    }
    peers
}

/// A deterministic address for a light's child, distinct from the light's own.
fn child_address(ieee: u64, parent: u16) -> u16 {
    let short = (ieee ^ (ieee >> 16) ^ (ieee >> 32) ^ (ieee >> 48)) as u16 % 0xFFF0;
    if short == 0 || short == parent {
        short.wrapping_add(1).max(1)
    } else {
        short
    }
}

fn elapsed_ms(start: Instant) -> u64 {
    start.elapsed().as_millis() as u64
}

async fn serve(world: &mut World, mut stream: TcpStream, start: Instant) -> Result<()> {
    stream.set_nodelay(true)?;
    world.on_connect();
    let mut decoder = HdlcDecoder::default();
    let mut buf = vec![0u8; 4_096];
    let mut ticker = tokio::time::interval(Duration::from_millis(TICK_MS));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        if !world.out.is_empty() {
            let bytes: Vec<u8> = world.out.drain(..).flat_map(|f| hdlc_encode(&f)).collect();
            stream.write_all(&bytes).await?;
        }
        tokio::select! {
            read = stream.read(&mut buf) => {
                let n = read?;
                if n == 0 {
                    return Ok(());
                }
                let now = elapsed_ms(start);
                for &b in &buf[..n] {
                    match decoder.push(b) {
                        Decoded::Frame(frame) => world.handle_spinel(&frame, now),
                        Decoded::Bad => eprintln!("rcp: dropped HDLC frame with bad FCS or framing"),
                        Decoded::Nothing => {}
                    }
                }
                world.tick(now);
            }
            _ = ticker.tick() => world.tick(elapsed_ms(start)),
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    if !cli.listen.ip().is_loopback() {
        bail!("emulator must bind loopback");
    }
    let kinds = cli
        .devices
        .split(',')
        .filter(|s| !s.trim().is_empty())
        .map(|s| Kind::parse(s).with_context(|| format!("unknown device kind {s:?}")))
        .collect::<Result<Vec<_>>>()?;
    if kinds.len() > MAX_PEERS {
        bail!("at most {MAX_PEERS} devices");
    }
    if let Some(dir) = &cli.state_dir {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    let cfg = PeerConfig {
        report_interval_ms: cli.report_interval_ms,
        link_key_request: cli.link_key_request,
        state_dir: cli.state_dir.clone(),
        green_power: cli.green_power.clone(),
        quiet_after_reconnect: cli.quiet_after_reconnect,
        silent_after_reconnect: cli.silent_after_reconnect,
        replay_after_reconnect: cli.replay_after_reconnect,
        analog_value: cli.analog_value,
        timeout_request: cli.timeout_request,
        link_status_ms: cli.link_status_ms,
        mute_lights_after_reconnect: cli.mute_lights_after_reconnect,
        ota_client: cli.ota_client,
        ota_received: cli.ota_received.clone(),
        sleepy_ota: cli
            .sleepy_ota
            .zip(cli.sleepy_ota_log.clone())
            .map(|(wake, log)| (wake, cli.sleepy_ota_period_ms, log)),
    };
    let seed = cli.seed.unwrap_or_else(rand::random);
    let mut peers = build_peers(&kinds, seed, cli.hwaddr, &cfg);
    if let Some(install) = &cli.install_code {
        let peer = peers
            .first_mut()
            .context("an install code needs a device")?;
        peer.ieee = install.ieee;
        peer.preconfigured = mmo_hash(&install.code);
        peer.log("joins only with its install-code key");
    }
    if cli.scene_add_unsupported {
        let light = peers
            .iter_mut()
            .find(|p| p.kind == Kind::Light)
            .context("a light that refuses Add Scene needs a light")?;
        light.scene_add_unsupported = true;
        light.log("takes no scene values: it stores scenes only from its state");
    }
    for p in &peers {
        p.log("present");
    }
    let mut world = World::new(cli.hwaddr, peers);
    for (channel, dbm) in cli.energy_dbm.map_or_else(Vec::new, |e| e.0) {
        world.energy[usize::from(channel - 11)] = dbm;
    }
    if cli.cues {
        world.cues = cli.state_dir.clone();
        world.pending_cues = vec![
            Cue::AddressConflict,
            Cue::ForeignPan,
            Cue::Announce,
            Cue::Reset,
        ];
        // The outage cue plays only with its duration given.
        if let Some(ms) = cli.sensor_outage_ms {
            world.pending_cues.push(Cue::SensorOutage { ms });
        }
    }
    if let Some(path) = &cli.green_power_sink {
        let index = world
            .peers
            .iter()
            .position(|p| p.kind == Kind::Light)
            .context("a Green Power sink needs a light")?;
        world.peers[index].remote_sink = Some(path.clone());
        world.peers[index].log("is a Green Power sink");
        world.sink = Some(RemoteSink {
            peer: index,
            presses: 0,
            steps: VecDeque::new(),
        });
        world.pending_cues.extend([
            Cue::GreenPowerPair,
            Cue::GreenPowerPress,
            Cue::GreenPowerCommission,
            Cue::GreenPowerTable,
            Cue::GreenPowerRemove,
        ]);
    }
    if cli.zigbee_direct {
        let light = world
            .peers
            .iter_mut()
            .find(|p| p.kind == Kind::Light)
            .context("a Zigbee Direct Device needs a light")?;
        light.virtual_device = Some(VirtualDevice {
            ieee: VIRTUAL_DEVICE,
            short: None,
            keys: Vec::new(),
            network_key: false,
        });
        light.log("is a Zigbee Direct Device");
        world.pending_cues.push(Cue::VirtualDeviceJoin);
    }
    if cli.reply_flood {
        let sensor = world
            .peers
            .iter_mut()
            .find(|p| p.kind == Kind::Sensor)
            .context("a reply flood needs a sleepy sensor")?;
        sensor.reply_flood = true;
        sensor.log("never receives the Check-in Response and sends no periodic reports");
        world.pending_cues.push(Cue::ReplyFlood);
    }
    if let Some(channel) = cli.touchlink_target {
        world.touchlink = Some(TouchlinkTarget {
            light: touchlink_fixture::Target::new(
                channel,
                cli.touchlink_mode == "silent",
                cli.touchlink_audit.clone(),
            ),
            refuse_20: cli.touchlink_mode == "refuse-20",
            replies: VecDeque::new(),
        });
    }
    let listener = TcpListener::bind(cli.listen).await?;
    if let Some(path) = &cli.ready_file {
        let temporary = path.with_extension("partial");
        std::fs::write(&temporary, listener.local_addr()?.to_string())?;
        std::fs::rename(&temporary, path)?;
    }
    println!("zeesm RCP emulator ready on {}", listener.local_addr()?);
    let start = Instant::now();
    loop {
        let (stream, addr) = listener.accept().await?;
        eprintln!("rcp: host connected from {addr}");
        if let Err(e) = serve(&mut world, stream, start).await {
            eprintln!("rcp: connection ended: {e:#}");
        } else {
            eprintln!("rcp: host disconnected");
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    const HW: u64 = 0x0012_4B00_0000_0001;
    const PAN: u16 = 0x1A62;
    const NWK_KEY: [u8; 16] = [
        0x01, 0x03, 0x05, 0x07, 0x09, 0x0B, 0x0D, 0x0F, 0x00, 0x02, 0x04, 0x06, 0x08, 0x0A, 0x0C,
        0x0D,
    ];

    fn hexbytes(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn crc_and_hdlc_roundtrip() {
        assert_eq!(crc16_x25(b"123456789"), 0x906E);
        let frame = vec![0x81, 0x02, 0x7E, 0x7D, 0x11, 0x13, 0xF8, 0x00, 0x20];
        let encoded = hdlc_encode(&frame);
        assert_eq!(encoded.iter().filter(|b| **b == 0x7E).count(), 2);
        assert!(!encoded[1..encoded.len() - 1].contains(&0x11));
        let mut d = HdlcDecoder::default();
        let mut got = Vec::new();
        for b in &encoded {
            if let Decoded::Frame(f) = d.push(*b) {
                got.push(f);
            }
        }
        assert_eq!(got, vec![frame.clone()]);
        let mut corrupt = encoded.clone();
        corrupt[2] ^= 0x01;
        let mut d = HdlcDecoder::default();
        let results: Vec<_> = corrupt.iter().map(|b| d.push(*b)).collect();
        assert!(results.contains(&Decoded::Bad));
        assert!(!results.iter().any(|r| matches!(r, Decoded::Frame(_))));
    }

    #[test]
    fn energy_scans_measure_one_channel_and_hold_the_radio_meanwhile() {
        let mut host = Host::new(&[], false);
        host.world.energy[usize::from(20u8 - 11)] = -42;
        // As OpenThread RCP firmware: the radio must be enabled and the mask name one channel.
        host.set(PROP_MAC_SCAN_MASK, &[20]);
        host.set(PROP_MAC_SCAN_PERIOD, &138u16.to_le_bytes());
        let status = |r: &[Reply]| {
            r.iter()
                .find(|r| r.prop == PROP_LAST_STATUS)
                .and_then(|r| get_packed(&r.value))
                .map(|(s, _)| s)
        };
        let refused = host.spinel(SPINEL_CMD_SET, PROP_MAC_SCAN_STATE, &[SCAN_STATE_ENERGY]);
        assert_eq!(
            status(&refused),
            Some(STATUS_INVALID_STATE),
            "radio disabled"
        );
        host.set(PROP_PHY_ENABLED, &[1]);
        host.set(PROP_MAC_SCAN_MASK, &[15, 20]);
        let refused = host.spinel(SPINEL_CMD_SET, PROP_MAC_SCAN_STATE, &[SCAN_STATE_ENERGY]);
        assert_eq!(
            status(&refused),
            Some(STATUS_INVALID_ARGUMENT),
            "two channels"
        );
        let refused = host.spinel(SPINEL_CMD_SET, PROP_MAC_SCAN_MASK, &[27]);
        assert_eq!(status(&refused), Some(STATUS_INVALID_ARGUMENT));
        host.set(PROP_MAC_SCAN_MASK, &[20]);
        host.set(PROP_MAC_SCAN_STATE, &[SCAN_STATE_ENERGY]);
        // While it measures, the radio cannot transmit or start another scan.
        let busy = MacFrame::new(
            MAC_DATA,
            PAN,
            MacAddr::Short(0xFFFF),
            MacAddr::Short(0),
            vec![0; 4],
        );
        assert_eq!(host.transmit(&busy), STATUS_INVALID_STATE);
        let refused = host.spinel(SPINEL_CMD_SET, PROP_MAC_SCAN_STATE, &[SCAN_STATE_ENERGY]);
        assert_eq!(status(&refused), Some(STATUS_INVALID_STATE));
        host.t += 100;
        host.world.tick(host.t);
        assert!(host.drain().is_empty(), "no result before the period ends");
        host.t += 40;
        host.world.tick(host.t);
        let reports = host.drain();
        let result = reports
            .iter()
            .find(|r| r.prop == PROP_MAC_ENERGY_SCAN_RESULT)
            .expect("energy scan result");
        assert_eq!(
            (result.tid, result.value.as_slice()),
            (0, &[20, (-42i8) as u8][..])
        );
        let idle = reports
            .iter()
            .find(|r| r.prop == PROP_MAC_SCAN_STATE)
            .expect("scan state");
        assert_eq!(
            (idle.tid, idle.value.as_slice()),
            (0, &[SCAN_STATE_IDLE][..])
        );
        // A quiet channel reports the floor, and the radio transmits again.
        host.set(PROP_MAC_SCAN_MASK, &[11]);
        host.set(PROP_MAC_SCAN_STATE, &[SCAN_STATE_ENERGY]);
        host.t += 140;
        host.world.tick(host.t);
        let quiet = host.drain();
        let result = quiet
            .iter()
            .find(|r| r.prop == PROP_MAC_ENERGY_SCAN_RESULT)
            .unwrap();
        assert_eq!(result.value, [11, QUIET_DBM as u8]);
        assert_eq!(host.transmit(&busy), STATUS_OK);
    }

    #[test]
    fn the_radio_filters_frames_by_channel_receiver_pan_and_address() {
        let mut rcp = Rcp::new(HW);
        for (property, value) in [
            (PROP_PHY_ENABLED, vec![1]),
            (PROP_MAC_LADDR, HW.to_be_bytes().to_vec()),
            (PROP_MAC_SADDR, 0u16.to_le_bytes().to_vec()),
            (PROP_MAC_PANID, PAN.to_le_bytes().to_vec()),
            (PROP_PHY_CHAN, vec![15]),
            (PROP_MAC_RAW_STREAM_ENABLED, vec![1]),
        ] {
            assert_eq!(rcp.set(property, &value), Ok(()));
        }
        let heard = |rcp: &Rcp, frame: &MacFrame, channel: u8| {
            let mut out = vec![];
            rcp.receive(&mut out, &frame.encode(), channel, 0);
            !out.is_empty()
        };
        let beacon_request = MacFrame::new(
            MAC_CMD,
            0xFFFF,
            MacAddr::Short(0xFFFF),
            MacAddr::None,
            vec![MAC_CMD_BEACON_REQUEST],
        );
        let mut association = MacFrame::new(
            MAC_CMD,
            PAN,
            MacAddr::Short(0),
            MacAddr::Ext(0x0011_2233_4455_6677),
            vec![MAC_CMD_ASSOC_REQUEST, 0x8e],
        );
        association.pan_comp = false;
        association.src_pan = Some(0xFFFF);
        let mut elsewhere = association.clone();
        elsewhere.dst_pan = Some(PAN ^ 1);
        let mut other_coordinator = association.clone();
        other_coordinator.dst = MacAddr::Short(0x1234);
        assert!(heard(&rcp, &beacon_request, 15));
        assert!(heard(&rcp, &association, 15));
        assert!(!heard(&rcp, &elsewhere, 15), "another PAN");
        assert!(!heard(&rcp, &other_coordinator, 15), "another address");
        assert!(!heard(&rcp, &beacon_request, 20), "another channel");
        // A beacon request names the broadcast PAN, so it passes whatever PAN the radio holds;
        // an association request then passes only with the radio's own PAN.
        assert_eq!(rcp.set(PROP_MAC_PANID, &(PAN ^ 1).to_le_bytes()), Ok(()));
        assert!(heard(&rcp, &beacon_request, 15));
        assert!(!heard(&rcp, &association, 15));
        assert_eq!(rcp.set(PROP_MAC_PANID, &PAN.to_le_bytes()), Ok(()));
        // With its receiver off when idle, or its raw stream off, the radio hears nothing.
        assert_eq!(rcp.set(PROP_MAC_RX_ON_WHEN_IDLE_MODE, &[0]), Ok(()));
        assert!(!heard(&rcp, &beacon_request, 15));
        assert_eq!(rcp.set(PROP_MAC_RX_ON_WHEN_IDLE_MODE, &[1]), Ok(()));
        assert!(heard(&rcp, &beacon_request, 15));
        assert_eq!(rcp.set(PROP_MAC_RAW_STREAM_ENABLED, &[0]), Ok(()));
        assert!(!heard(&rcp, &beacon_request, 15));
    }

    #[test]
    fn a_touchlink_light_answers_and_acknowledges_only_on_its_channel() {
        let mut host = Host::new(&[], false);
        host.world.touchlink = Some(TouchlinkTarget {
            light: touchlink_fixture::Target::new(20, false, None),
            refuse_20: false,
            replies: VecDeque::new(),
        });
        host.set(PROP_PHY_ENABLED, &[1]);
        host.set(PROP_MAC_PANID, &PAN.to_le_bytes());
        host.set(PROP_PHY_CHAN, &[15]);
        host.set(PROP_MAC_RAW_STREAM_ENABLED, &[1]);
        // Inter-PAN frames as a host builds them: to PAN 0xFFFF, from the coordinator's PAN
        // and IEEE address, stub NWK header, Inter-PAN APS header, Touchlink ZCL frame.
        let inter_pan = |to: Option<u64>, command: u8, transaction: u32, extra: &[u8]| {
            let mut f = match to {
                None => vec![0x01, 0xc8, 7, 0xff, 0xff, 0xff, 0xff],
                Some(ieee) => {
                    let mut f = vec![0x21, 0xcc, 7, 0xff, 0xff];
                    f.extend(ieee.to_le_bytes());
                    f
                }
            };
            f.extend(PAN.to_le_bytes());
            f.extend(HW.to_le_bytes());
            f.extend([0x0b, 0x00, if to.is_some() { 0x03 } else { 0x0b }]);
            f.extend(0x1000u16.to_le_bytes());
            f.extend(0xc05eu16.to_le_bytes());
            f.extend([0x11, 1, command]);
            f.extend(transaction.to_le_bytes());
            f.extend(extra);
            f
        };
        let send = |host: &mut Host, psdu: &[u8], channel: u8| {
            let mut v = ((psdu.len() + 2) as u16).to_le_bytes().to_vec();
            v.extend(psdu);
            v.extend([0, 0, channel, 4, 3, 1, 0, 0, 1]);
            v.extend([0; 8]);
            v.push(channel);
            let r = host.spinel(SPINEL_CMD_SET, PROP_STREAM_RAW, &v);
            let status = r
                .iter()
                .find(|r| r.prop == PROP_LAST_STATUS)
                .expect("transmit status");
            get_packed(&status.value).unwrap().0
        };
        let answers = |host: &mut Host| -> Vec<MacFrame> {
            host.t += TOUCHLINK_REPLY_MS + TICK_MS;
            host.world.tick(host.t);
            host.drain()
                .into_iter()
                .filter(|r| r.prop == PROP_STREAM_RAW)
                .map(|r| {
                    let len = usize::from(le16(&r.value, 0).unwrap());
                    MacFrame::parse(&r.value[2..2 + len - 2]).unwrap()
                })
                .collect()
        };
        // On the network's channel the light hears nothing.
        assert_eq!(
            send(&mut host, &inter_pan(None, 0x00, 1, &[0x04, 0x12]), 15),
            STATUS_OK
        );
        assert!(answers(&mut host).is_empty());
        // On its channel it answers the coordinator with a scan response for the transaction.
        host.set(PROP_PHY_CHAN, &[20]);
        assert_eq!(
            send(&mut host, &inter_pan(None, 0x00, 2, &[0x04, 0x12]), 20),
            STATUS_OK
        );
        let heard = answers(&mut host);
        assert_eq!(heard.len(), 1);
        assert_eq!(
            (heard[0].dst_pan, heard[0].dst),
            (Some(0xFFFF), MacAddr::Ext(HW))
        );
        let zcl = &heard[0].payload[3 + 4..];
        assert_eq!(zcl[2], 0x01, "scan response");
        assert_eq!(&zcl[3..7], &2u32.to_le_bytes());
        // An answer arriving after the radio moved on is not received.
        assert_eq!(
            send(&mut host, &inter_pan(None, 0x00, 3, &[0x04, 0x12]), 20),
            STATUS_OK
        );
        host.set(PROP_PHY_CHAN, &[15]);
        assert!(answers(&mut host).is_empty());
        // The light acknowledges a unicast to it on its channel only.
        let identify = inter_pan(Some(touchlink_fixture::IEEE), 0x06, 3, &[5, 0]);
        assert_eq!(send(&mut host, &identify, 15), STATUS_NO_ACK);
        host.set(PROP_PHY_CHAN, &[20]);
        assert_eq!(send(&mut host, &identify, 20), STATUS_OK);
        // A radio refusing channel 20 answers the move with an error status.
        host.world.touchlink.as_mut().unwrap().refuse_20 = true;
        host.set(PROP_PHY_CHAN, &[15]);
        let refused = host.spinel(SPINEL_CMD_SET, PROP_PHY_CHAN, &[20]);
        assert_eq!(
            get_packed(&refused[0].value).map(|(s, _)| (refused[0].prop, s)),
            Some((PROP_LAST_STATUS, STATUS_INVALID_ARGUMENT))
        );
        assert_eq!(host.world.rcp.chan, 15);
    }

    #[test]
    fn packed_uint_roundtrip() {
        for (v, enc) in [
            (0u32, vec![0x00]),
            (0x7F, vec![0x7F]),
            (0x80, vec![0x80, 0x01]),
            (0x1303, vec![0x83, 0x26]),
            (0x3FFF, vec![0xFF, 0x7F]),
            (0x4000, vec![0x80, 0x80, 0x01]),
        ] {
            assert_eq!(packed(v), enc);
            assert_eq!(get_packed(&enc), Some((v, enc.len())));
        }
        assert_eq!(get_packed(&[0x80]), None);
    }

    #[test]
    fn mmo_install_code_vector() {
        let input = hexbytes("83FED3407A939723A5C639B26916D505C3B5");
        assert_eq!(
            mmo_hash(&input).to_vec(),
            hexbytes("66B6900981E1EE3CA4206B6B861C02BB")
        );
    }

    #[test]
    fn ccm_star_roundtrip_with_level_patching() {
        let header = NwkHeader {
            fc: 0x0208 | 0x40,
            dst: 0x0000,
            src: 0x1234,
            radius: 30,
            seq: 7,
            dst_ieee: None,
            src_ieee: Some(0x1122_3344_5566_7788),
            source_route: None,
        }
        .encode();
        let aux = Aux {
            control: NWK_SEC_CONTROL,
            counter: 0x0102_0304,
            src: Some(0x1122_3344_5566_7788),
            key_seq: Some(0),
        };
        let payload = b"zigbee payload".to_vec();
        let frame = ccm_seal(&header, &aux, &NWK_KEY, 0x1122_3344_5566_7788, &payload);
        assert_eq!(frame[header.len()], NWK_SEC_CONTROL, "level 0 over the air");
        assert_eq!(frame.len(), header.len() + 14 + payload.len() + 4);
        let (got_aux, plain) = ccm_open(&frame, header.len(), &NWK_KEY, None).unwrap();
        assert_eq!(plain, payload);
        assert_eq!(got_aux, aux);
        // The ciphertext was produced with level 5 in the nonce and authentication data.
        let mut level5 = header.clone();
        let mut aux5 = aux.clone();
        aux5.control |= 5;
        level5.extend(aux5.encode());
        let cipher = CcmStar::new((&NWK_KEY).into());
        let mut body = payload.clone();
        let nonce = ccm_nonce(0x1122_3344_5566_7788, aux.counter, aux5.control);
        let tag = cipher
            .encrypt_in_place_detached((&nonce).into(), &level5, &mut body)
            .unwrap();
        assert_eq!(&frame[header.len() + 14..frame.len() - 4], &body[..]);
        assert_eq!(&frame[frame.len() - 4..], &tag[..]);
        let mut tampered = frame.clone();
        tampered[3] ^= 1;
        assert!(ccm_open(&tampered, header.len(), &NWK_KEY, None).is_none());
    }

    #[test]
    fn mac_frame_roundtrip() {
        let mut f = MacFrame::new(
            MAC_CMD,
            PAN,
            MacAddr::Short(0),
            MacAddr::Ext(0x0102_0304_0506_0708),
            vec![1, 0x8E],
        );
        f.pan_comp = false;
        f.src_pan = Some(0xFFFF);
        f.seq = 9;
        let enc = f.encode();
        assert_eq!(&enc[..3], &[0x23, 0xC8, 9]);
        assert_eq!(MacFrame::parse(&enc).unwrap(), f);
    }

    // ----- scripted coordinator -----

    struct Host {
        world: World,
        tid: u8,
        mac_seq: u8,
        nwk_seq: u8,
        nwk_counter: u32,
        aps_counter: u8,
        t: u64,
        rx: VecDeque<MacFrame>,
    }

    struct Reply {
        tid: u8,
        cmd: u32,
        prop: u32,
        value: Vec<u8>,
    }

    impl Host {
        fn new(kinds: &[Kind], link_key_request: bool) -> Self {
            let cfg = PeerConfig {
                report_interval_ms: 10_000,
                link_key_request,
                state_dir: None,
                green_power: None,
                quiet_after_reconnect: false,
                silent_after_reconnect: false,
                replay_after_reconnect: false,
                analog_value: false,
                timeout_request: 3,
                link_status_ms: 0,
                mute_lights_after_reconnect: false,
                ota_client: false,
                ota_received: None,
                sleepy_ota: None,
            };
            let peers = build_peers(kinds, 1, HW, &cfg);
            Host {
                world: World::new(HW, peers),
                tid: 1,
                mac_seq: 0,
                nwk_seq: 0,
                nwk_counter: 1,
                aps_counter: 0,
                t: 0,
                rx: VecDeque::new(),
            }
        }

        /// Sends a Spinel command through the HDLC codec and returns the decoded replies.
        fn spinel(&mut self, cmd: u32, prop: u32, value: &[u8]) -> Vec<Reply> {
            self.tid = self.tid % 15 + 1;
            let wire = hdlc_encode(&spinel_frame(self.tid, cmd, prop, value));
            let mut d = HdlcDecoder::default();
            for b in wire {
                if let Decoded::Frame(f) = d.push(b) {
                    self.world.handle_spinel(&f, self.t);
                }
            }
            self.drain()
        }

        fn drain(&mut self) -> Vec<Reply> {
            let mut d = HdlcDecoder::default();
            let mut out = Vec::new();
            for f in std::mem::take(&mut self.world.out) {
                for b in hdlc_encode(&f) {
                    if let Decoded::Frame(f) = d.push(b) {
                        let (cmd, n) = get_packed(&f[1..]).unwrap();
                        let (prop, m) = get_packed(&f[1 + n..]).unwrap();
                        out.push(Reply {
                            tid: f[0] & 0x0F,
                            cmd,
                            prop,
                            value: f[1 + n + m..].to_vec(),
                        });
                    }
                }
            }
            out
        }

        fn set(&mut self, prop: u32, value: &[u8]) {
            let r = self.spinel(SPINEL_CMD_SET, prop, value);
            assert_eq!(r.len(), 1);
            assert_eq!(
                (r[0].tid, r[0].cmd, r[0].prop),
                (self.tid, SPINEL_CMD_IS, prop)
            );
            assert_eq!(r[0].value, value);
        }

        /// Transmits a PSDU (with an FCS placeholder and channel metadata); returns LAST_STATUS.
        fn transmit(&mut self, frame: &MacFrame) -> u32 {
            let mut f = frame.clone();
            f.seq = self.mac_seq;
            self.mac_seq = self.mac_seq.wrapping_add(1);
            let psdu = f.encode();
            let mut v = ((psdu.len() + 2) as u16).to_le_bytes().to_vec();
            v.extend(psdu);
            v.extend_from_slice(&[0, 0, 15, 0x7F, 0x00]);
            let r = self.spinel(SPINEL_CMD_SET, PROP_STREAM_RAW, &v);
            let status = r
                .iter()
                .find(|r| r.tid == self.tid && r.prop == PROP_LAST_STATUS)
                .expect("transmit status");
            get_packed(&status.value).unwrap().0
        }

        /// Advances time until a received frame satisfies `pred`.
        fn wait_rx(&mut self, limit_ms: u64, pred: impl Fn(&MacFrame) -> bool) -> MacFrame {
            let end = self.t + limit_ms;
            loop {
                while let Some(f) = self.rx.pop_front() {
                    if pred(&f) {
                        return f;
                    }
                }
                if self.t >= end {
                    break;
                }
                self.t += TICK_MS;
                self.world.tick(self.t);
                for r in self.drain() {
                    if r.cmd != SPINEL_CMD_IS || r.prop != PROP_STREAM_RAW {
                        continue;
                    }
                    let len = usize::from(le16(&r.value, 0).unwrap());
                    let psdu = &r.value[2..2 + len - 2];
                    let fcs = le16(&r.value, len).unwrap();
                    assert_eq!(fcs, mac_fcs(psdu));
                    let meta = &r.value[2 + len..];
                    assert_eq!(meta.len(), 4 + 2 + 10);
                    assert_eq!(le16(meta, 4), Some(10));
                    assert_eq!(meta[6], 15);
                    self.rx.push_back(MacFrame::parse(psdu).unwrap());
                }
            }
            panic!("expected frame not received within {limit_ms} ms");
        }

        fn nwk_to(&mut self, dst: u16, secured: bool, aps: &[u8]) -> MacFrame {
            let header = NwkHeader {
                fc: 0x0008 | if secured { 0x0200 } else { 0 },
                dst,
                src: COORDINATOR,
                radius: 30,
                seq: self.nwk_seq,
                dst_ieee: None,
                src_ieee: secured.then_some(HW),
                source_route: None,
            };
            self.nwk_seq = self.nwk_seq.wrapping_add(1);
            let payload = if secured {
                let aux = Aux {
                    control: NWK_SEC_CONTROL,
                    counter: self.nwk_counter,
                    src: Some(HW),
                    key_seq: Some(0),
                };
                self.nwk_counter += 1;
                ccm_seal(&header.encode(), &aux, &NWK_KEY, HW, aps)
            } else {
                let mut b = header.encode();
                b.extend_from_slice(aps);
                b
            };
            MacFrame::new(
                MAC_DATA,
                PAN,
                MacAddr::Short(dst),
                MacAddr::Short(COORDINATOR),
                payload,
            )
        }

        fn zcl_to(&mut self, dst: u16, cluster: u16, zcl: &[u8]) -> MacFrame {
            let mut aps = vec![0x40, 1];
            aps.extend_from_slice(&cluster.to_le_bytes());
            aps.extend_from_slice(&HA_PROFILE.to_le_bytes());
            aps.push(1);
            aps.push(self.aps_counter);
            self.aps_counter = self.aps_counter.wrapping_add(1);
            aps.extend_from_slice(zcl);
            self.nwk_to(dst, true, &aps)
        }
    }

    /// Opens a NWK-secured frame from a peer and returns (NWK header, APS header, APS payload).
    fn open_peer_frame(f: &MacFrame) -> (NwkHeader, ApsHeader, Vec<u8>) {
        let (h, hlen) = NwkHeader::parse(&f.payload).unwrap();
        assert!(h.secured());
        assert_eq!(f.payload[hlen] & 7, 0);
        let (aux, plain) = ccm_open(&f.payload, hlen, &NWK_KEY, None).unwrap();
        assert_eq!(aux.src, h.src_ieee);
        let (a, alen) = ApsHeader::parse(&plain).unwrap();
        (h, a, plain[alen..].to_vec())
    }

    #[test]
    fn light_joins_through_scripted_coordinator() {
        let mut host = Host::new(&[Kind::Light], false);
        host.world.on_connect();
        let reset = host.drain();
        assert_eq!(reset.len(), 1);
        assert_eq!(
            (reset[0].tid, reset[0].prop, reset[0].value.clone()),
            (0, PROP_LAST_STATUS, packed(STATUS_RESET_POWER_ON))
        );
        let hw = host.spinel(SPINEL_CMD_GET, PROP_HWADDR, &[]);
        assert_eq!(hw[0].value, vec![0x00, 0x12, 0x4B, 0, 0, 0, 0, 0x01]);
        let unknown = host.spinel(SPINEL_CMD_GET, 0x4242, &[]);
        assert_eq!(
            (unknown[0].prop, unknown[0].value.clone()),
            (PROP_LAST_STATUS, packed(STATUS_PROP_NOT_FOUND))
        );
        host.set(PROP_PHY_ENABLED, &[1]);
        host.set(PROP_PHY_CHAN, &[15]);
        host.set(PROP_MAC_PANID, &PAN.to_le_bytes());
        host.set(PROP_MAC_SADDR, &COORDINATOR.to_le_bytes());
        host.set(PROP_MAC_LADDR, &HW.to_be_bytes());
        host.set(PROP_MAC_RAW_STREAM_ENABLED, &[1]);

        let peer_ieee = host.world.peers[0].ieee;
        host.wait_rx(3_000, |f| f.command() == Some(MAC_CMD_BEACON_REQUEST));
        let mut beacon_payload = vec![0xFF, 0xCF, 0x00, 0x00, 0x00, 0x22, 0x84];
        beacon_payload.extend_from_slice(&0xDDDD_0000_0000_0001u64.to_le_bytes());
        beacon_payload.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0x00]);
        let mut beacon = MacFrame::new(
            MAC_BEACON,
            PAN,
            MacAddr::None,
            MacAddr::Short(COORDINATOR),
            beacon_payload,
        );
        beacon.src_pan = Some(PAN);
        assert_eq!(host.transmit(&beacon), STATUS_OK);

        let assoc = host.wait_rx(1_000, |f| f.command() == Some(MAC_CMD_ASSOC_REQUEST));
        assert_eq!(assoc.src, MacAddr::Ext(peer_ieee));
        assert_eq!(assoc.src_pan, Some(0xFFFF));
        assert_eq!((assoc.dst_pan, assoc.dst), (Some(PAN), MacAddr::Short(0)));
        assert_eq!(assoc.payload, vec![MAC_CMD_ASSOC_REQUEST, 0x8E]);
        assert!(assoc.ack_req);

        let poll = host.wait_rx(1_000, |f| f.command() == Some(MAC_CMD_DATA_REQUEST));
        assert_eq!(poll.src, MacAddr::Ext(peer_ieee));
        let short = 0x4C21u16;
        let mut response = MacFrame::new(
            MAC_CMD,
            PAN,
            MacAddr::Ext(peer_ieee),
            MacAddr::Ext(HW),
            vec![MAC_CMD_ASSOC_RESPONSE, 0x21, 0x4C, 0x00],
        );
        response.ack_req = true;
        assert_eq!(host.transmit(&response), STATUS_OK);

        // A unicast to a short address nobody owns is not acknowledged.
        let stray = MacFrame::new(
            MAC_DATA,
            PAN,
            MacAddr::Short(0x7777),
            MacAddr::Short(0),
            vec![0; 4],
        );
        assert_eq!(host.transmit(&stray), STATUS_NO_ACK);

        // Transport key: NWK unsecured, APS secured with the key-transport key (key id 2).
        let mut tk = vec![APS_CMD_TRANSPORT_KEY, KEY_TYPE_NETWORK];
        tk.extend_from_slice(&NWK_KEY);
        tk.push(0);
        tk.extend_from_slice(&peer_ieee.to_le_bytes());
        tk.extend_from_slice(&HW.to_le_bytes());
        let aux = Aux {
            control: 0x30,
            counter: 1,
            src: Some(HW),
            key_seq: None,
        };
        let aps = ccm_seal(
            &aps_command_header(true, 0),
            &aux,
            &key_transport_key(&DEFAULT_TC_LINK_KEY),
            HW,
            &tk,
        );
        let tk_frame = host.nwk_to(short, false, &aps);
        assert_eq!(host.transmit(&tk_frame), STATUS_OK);

        let annce = host.wait_rx(1_000, |f| f.ftype == MAC_DATA);
        assert_eq!(annce.dst, MacAddr::Short(0xFFFF));
        let (nwk, a, zdo) = open_peer_frame(&annce);
        assert_eq!((nwk.dst, nwk.src, nwk.radius), (0xFFFD, short, 30));
        assert_eq!(nwk.src_ieee, Some(peer_ieee));
        assert_eq!(
            (a.fc, a.dst_ep, a.cluster, a.profile, a.src_ep),
            (0x08, Some(0), 0x0013, 0, 0)
        );
        assert_eq!(&zdo[1..3], &short.to_le_bytes());
        assert_eq!(&zdo[3..11], &peer_ieee.to_le_bytes());
        assert_eq!(zdo[11], 0x8E);
        let net = host.world.peers[0].net.clone().expect("joined");
        assert_eq!(
            (net.short, net.pan, net.channel, net.nwk_key),
            (short, PAN, 15, NWK_KEY)
        );

        // Toggle On/Off: expect Default Response, then an attribute report to the coordinator.
        let on = host.zcl_to(short, 0x0006, &[0x01, 0x21, 0x01]);
        assert_eq!(host.transmit(&on), STATUS_OK);
        let mut seen = Vec::new();
        while seen.len() < 3 {
            let f = host.wait_rx(500, |f| f.ftype == MAC_DATA);
            let (_, a, body) = open_peer_frame(&f);
            seen.push((a.frame_type(), a.cluster, body));
        }
        assert_eq!(seen[0].0, 2, "APS acknowledgement first");
        assert_eq!(seen[1], (0, 0x0006, vec![0x18, 0x21, 0x0B, 0x01, 0x00]));
        assert_eq!(seen[2].1, 0x0006);
        assert_eq!(&seen[2].2[2..], &[0x0A, 0x00, 0x00, 0x10, 0x01]);
        assert!(host.world.peers[0].on);

        // A replayed NWK frame counter is rejected.
        host.nwk_counter -= 1;
        let replay = host.zcl_to(short, 0x0006, &[0x01, 0x22, 0x00]);
        assert_eq!(host.transmit(&replay), STATUS_OK);
        host.t += 50;
        host.world.tick(host.t);
        assert!(host.world.peers[0].on);
    }

    #[test]
    fn sleepy_sensor_requires_source_match_for_pending_data() {
        let rcp = Rcp {
            src_match_enabled: true,
            src_short: vec![0x1111],
            phy_enabled: true,
            raw_enabled: true,
            chan: 15,
            panid: PAN,
            saddr: 0,
            ..Rcp::new(HW)
        };
        let mut out = Vec::new();
        let poll = |src| {
            let mut f = MacFrame::new(
                MAC_CMD,
                PAN,
                MacAddr::Short(0),
                src,
                vec![MAC_CMD_DATA_REQUEST],
            );
            f.seq = 1;
            f.encode()
        };
        assert_eq!(
            rcp.receive(&mut out, &poll(MacAddr::Short(0x1111)), 15, 0),
            (true, true)
        );
        assert_eq!(
            rcp.receive(&mut out, &poll(MacAddr::Short(0x2222)), 15, 0),
            (true, false)
        );
        assert_eq!(
            rcp.receive(&mut out, &poll(MacAddr::Short(0x1111)), 16, 0),
            (false, false)
        );
        assert_eq!(out.len(), 2);
    }

    fn coordinator_beacon() -> MacFrame {
        let mut payload = vec![0xFF, 0xCF, 0x00, 0x00, 0x00, 0x22, 0x84];
        payload.extend_from_slice(&0xDDDD_0000_0000_0001u64.to_le_bytes());
        payload.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0x00]);
        let mut beacon = MacFrame::new(
            MAC_BEACON,
            PAN,
            MacAddr::None,
            MacAddr::Short(COORDINATOR),
            payload,
        );
        beacon.src_pan = Some(PAN);
        beacon
    }

    /// Opens a peer's NWK-secured frame and returns the header and decrypted NWK payload.
    fn open_nwk(f: &MacFrame) -> (NwkHeader, Vec<u8>) {
        let (h, hlen) = NwkHeader::parse(&f.payload).unwrap();
        let (_, plain) = ccm_open(&f.payload, hlen, &NWK_KEY, None).unwrap();
        (h, plain)
    }

    /// Opens an APS-secured command with `key`; returns (APS header, aux, command payload).
    fn open_aps_command(plain: &[u8], key: &[u8; 16]) -> (ApsHeader, Aux, Vec<u8>) {
        let (a, alen) = ApsHeader::parse(plain).unwrap();
        assert!(a.secured());
        assert_eq!(a.frame_type(), 1);
        let (aux, body) = ccm_open(plain, alen, key, None).unwrap();
        (a, aux, body)
    }

    #[test]
    fn sleepy_sensor_joins_indirectly_and_verifies_link_key() {
        let mut host = Host::new(&[Kind::Sensor], true);
        host.world.on_connect();
        host.drain();
        host.set(PROP_PHY_ENABLED, &[1]);
        host.set(PROP_PHY_CHAN, &[15]);
        host.set(PROP_MAC_PANID, &PAN.to_le_bytes());
        host.set(PROP_MAC_SADDR, &COORDINATOR.to_le_bytes());
        host.set(PROP_MAC_RAW_STREAM_ENABLED, &[1]);
        host.set(PROP_SRC_MATCH_ENABLED, &[1]);
        let ieee = host.world.peers[0].ieee;
        let short = 0x5A01u16;

        host.wait_rx(3_000, |f| f.command() == Some(MAC_CMD_BEACON_REQUEST));
        assert_eq!(host.transmit(&coordinator_beacon()), STATUS_OK);
        let assoc = host.wait_rx(1_000, |f| f.command() == Some(MAC_CMD_ASSOC_REQUEST));
        assert_eq!(assoc.payload, vec![MAC_CMD_ASSOC_REQUEST, 0x80]);
        let response = MacFrame::new(
            MAC_CMD,
            PAN,
            MacAddr::Ext(ieee),
            MacAddr::Ext(HW),
            vec![MAC_CMD_ASSOC_RESPONSE, 0x01, 0x5A, 0x00],
        );

        // Without a source-match entry the poll is acknowledged without frame pending, so the
        // sleeping device misses the response.
        host.wait_rx(1_000, |f| f.command() == Some(MAC_CMD_DATA_REQUEST));
        assert_eq!(host.transmit(&response), STATUS_NO_ACK);
        // Spinel carries the EUI-64 most significant byte first.
        let inserted = host.spinel(SPINEL_CMD_INSERT, PROP_SRC_MATCH_EXT, &ieee.to_be_bytes());
        assert_eq!(inserted[0].cmd, SPINEL_CMD_INSERTED);
        assert_eq!(inserted[0].value, ieee.to_be_bytes().to_vec());
        host.wait_rx(1_000, |f| f.command() == Some(MAC_CMD_DATA_REQUEST));
        assert_eq!(host.transmit(&response), STATUS_OK);

        // Network key, delivered indirectly after a short-address poll.
        host.spinel(
            SPINEL_CMD_INSERT,
            PROP_SRC_MATCH_SHORT,
            &short.to_le_bytes(),
        );
        let mut tk = vec![APS_CMD_TRANSPORT_KEY, KEY_TYPE_NETWORK];
        tk.extend_from_slice(&NWK_KEY);
        tk.push(0);
        tk.extend_from_slice(&ieee.to_le_bytes());
        tk.extend_from_slice(&HW.to_le_bytes());
        let ktk = key_transport_key(&DEFAULT_TC_LINK_KEY);
        let aux = Aux {
            control: 0x30,
            counter: 1,
            src: Some(HW),
            key_seq: None,
        };
        let aps = ccm_seal(&aps_command_header(true, 0), &aux, &ktk, HW, &tk);
        let tk_frame = host.nwk_to(short, false, &aps);
        let poll = host.wait_rx(1_000, |f| f.command() == Some(MAC_CMD_DATA_REQUEST));
        assert_eq!(poll.src, MacAddr::Short(short));
        assert_eq!(host.transmit(&tk_frame), STATUS_OK);

        let annce = host.wait_rx(500, |f| f.ftype == MAC_DATA);
        let (h, _) = open_nwk(&annce);
        assert_eq!((h.dst, h.frame_type()), (0xFFFD, NWK_DATA));
        let timeout = host.wait_rx(500, |f| f.ftype == MAC_DATA);
        let (h, p) = open_nwk(&timeout);
        assert_eq!(
            (h.dst, h.frame_type(), p[0]),
            (0, NWK_CMD, NWK_CMD_ED_TIMEOUT_REQUEST)
        );

        // Request Key secured with the default TC link key (key id 0).
        let request = host.wait_rx(500, |f| f.ftype == MAC_DATA);
        let (_, plain) = open_nwk(&request);
        let (_, aux, body) = open_aps_command(&plain, &DEFAULT_TC_LINK_KEY);
        assert_eq!((aux.key_id(), aux.src), (0, Some(ieee)));
        assert_eq!(body, vec![APS_CMD_REQUEST_KEY, KEY_TYPE_TC_LINK]);

        // Unique link key, secured with the key-transport key of the current (default) key.
        let new_key = [0x5Bu8; 16];
        let mut tk = vec![APS_CMD_TRANSPORT_KEY, KEY_TYPE_TC_LINK];
        tk.extend_from_slice(&new_key);
        tk.extend_from_slice(&ieee.to_le_bytes());
        tk.extend_from_slice(&HW.to_le_bytes());
        let aux = Aux {
            control: 0x30,
            counter: 2,
            src: Some(HW),
            key_seq: None,
        };
        let aps = ccm_seal(&aps_command_header(true, 1), &aux, &ktk, HW, &tk);
        let frame = host.nwk_to(short, true, &aps);
        host.wait_rx(1_000, |f| f.command() == Some(MAC_CMD_DATA_REQUEST));
        assert_eq!(host.transmit(&frame), STATUS_OK);

        let verify = host.wait_rx(500, |f| f.ftype == MAC_DATA);
        let (_, plain) = open_nwk(&verify);
        // Verify-Key travels with NWK security only.
        let (header, length) = ApsHeader::parse(&plain).unwrap();
        assert!(!header.secured());
        assert_eq!(header.frame_type(), 1);
        let body = plain[length..].to_vec();
        let mut expected = vec![APS_CMD_VERIFY_KEY, KEY_TYPE_TC_LINK];
        expected.extend_from_slice(&ieee.to_le_bytes());
        expected.extend_from_slice(&hmac_mmo(&new_key, &[0x03]));
        assert_eq!(body, expected);

        let mut confirm = vec![APS_CMD_CONFIRM_KEY, 0x00, KEY_TYPE_TC_LINK];
        confirm.extend_from_slice(&ieee.to_le_bytes());
        let aux = Aux {
            control: 0x20,
            counter: 3,
            src: Some(HW),
            key_seq: None,
        };
        let aps = ccm_seal(&aps_command_header(true, 2), &aux, &new_key, HW, &confirm);
        let frame = host.nwk_to(short, true, &aps);
        host.wait_rx(1_000, |f| f.command() == Some(MAC_CMD_DATA_REQUEST));
        assert_eq!(host.transmit(&frame), STATUS_OK);
        let peer = &host.world.peers[0];
        assert_eq!(peer.link, LinkKey::Verified);
        assert_eq!(peer.net.as_ref().unwrap().tc_link_key, new_key);
    }

    #[test]
    fn persisted_state_survives_restart() {
        let dir = std::env::temp_dir().join(format!("zeesm-rcp-state-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = PeerConfig {
            report_interval_ms: 10_000,
            link_key_request: false,
            state_dir: Some(dir.clone()),
            green_power: None,
            quiet_after_reconnect: false,
            silent_after_reconnect: false,
            replay_after_reconnect: false,
            analog_value: false,
            timeout_request: 3,
            link_status_ms: 0,
            mute_lights_after_reconnect: false,
            ota_client: false,
            ota_received: None,
            sleepy_ota: None,
        };
        let mut peers = build_peers(&[Kind::Light], 7, HW, &cfg);
        let beacon = Beacon {
            pan: PAN,
            coord: 0,
            ext_pan: 1,
            channel: 20,
        };
        peers[0].complete_join(beacon, 0x1234, NWK_KEY, 0, HW, 0);
        let sent = peers[0].net.as_ref().unwrap().nwk_counter;
        let restored = build_peers(&[Kind::Light], 99, HW, &cfg);
        let net = restored[0].net.as_ref().expect("restored join");
        assert_eq!(restored[0].ieee, peers[0].ieee);
        assert_eq!(
            (net.short, net.pan, net.channel, net.nwk_key),
            (0x1234, PAN, 20, NWK_KEY)
        );
        assert!(net.nwk_counter >= sent + COUNTER_RESTORE_GAP - COUNTER_PERSIST_STEP);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
