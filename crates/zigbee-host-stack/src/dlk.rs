//! Zigbee PRO 2023 dynamic link key negotiation: SPEKE over Curve25519 (Annex J.1), with the
//! AES-MMO-128 or SHA-256 hash, and the TLVs that carry it (Annex I).
use crate::security::{self, Key};
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

/// apscWellKnownPSK, "ZigBeeAlliance18": the pre-shared secret of an anonymous negotiation.
pub const WELL_KNOWN_PSK: &[u8; 16] = b"ZigBeeAlliance18";

/// Key negotiation protocols (Selected Key Negotiation Method TLV, Table 2-80).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// SPEKE using Curve25519 with the AES-MMO-128 hash.
    AesMmo = 1,
    /// SPEKE using Curve25519 with the SHA-256 hash.
    Sha256 = 2,
}
impl Method {
    pub fn from_protocol(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::AesMmo),
            2 => Some(Self::Sha256),
            _ => None,
        }
    }
    /// The bit of this protocol in a Key Negotiation Protocols bitmask (Table I-4).
    pub fn bit(self) -> u8 {
        1 << self as u8
    }
}

/// Pre-shared secrets (Selected Pre-shared Secret Enumeration, Table 2-81).
pub const SECRET_AUTHENTICATION_TOKEN: u8 = 0;
pub const SECRET_INSTALL_CODE: u8 = 1;
pub const SECRET_WELL_KNOWN: u8 = 255;
/// Bits of a Pre-shared Secrets bitmask (Table I-5).
pub const SECRETS_AUTHENTICATION_TOKEN: u8 = 1 << 0;
pub const SECRETS_INSTALL_CODE: u8 = 1 << 1;

/// The generator G = H*(PSK). AES-MMO's 128-bit output is repeated to 256 bits; SHA-256's
/// first byte is set to 0x09 to avoid weak generators.
pub fn generator(method: Method, psk: &[u8]) -> [u8; 32] {
    let mut g = [0; 32];
    match method {
        Method::AesMmo => {
            let h = security::mmo(psk);
            g[..16].copy_from_slice(&h);
            g[16..].copy_from_slice(&h);
        }
        Method::Sha256 => {
            g.copy_from_slice(&Sha256::digest(psk));
            g[0] = 0x09;
        }
    }
    g
}

/// 32 secret bytes for `context` from secret entropy: HMAC-SHA-256 as a pseudorandom function.
pub fn expand(entropy: &[u8; 32], context: &[u8]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(entropy).expect("any key length");
    mac.update(context);
    mac.finalize().into_bytes().into()
}

/// Q = dG with X25519 (the private key is clamped as RFC 7748 decodes scalars).
pub fn public_point(private: [u8; 32], generator: [u8; 32]) -> [u8; 32] {
    x25519_dalek::x25519(private, generator)
}

/// The derived link key from the local private key and the partner's public point; `None`
/// for a partner point that makes the shared secret trivial (small-order points, J.1.4).
pub fn derive(
    method: Method,
    psk: &[u8],
    private: [u8; 32],
    (initiator, initiator_point): (u64, [u8; 32]),
    (responder, responder_point): (u64, [u8; 32]),
    partner_point: [u8; 32],
) -> Option<Key> {
    let g = generator(method, psk);
    let xk = x25519_dalek::x25519(private, partner_point);
    if xk == [0; 32] {
        return None;
    }
    // The session identifier orders both identities as integers (OUI most significant).
    let (first, second) = if initiator < responder {
        ((initiator, initiator_point), (responder, responder_point))
    } else {
        ((responder, responder_point), (initiator, initiator_point))
    };
    let mut input = Vec::with_capacity(32 + 80 + 32);
    input.extend(xk);
    for (identity, point) in [first, second] {
        input.extend(identity.to_le_bytes());
        input.extend(point);
    }
    input.extend(g);
    Some(match method {
        Method::AesMmo => security::hmac(&security::mmo(&input), &[0x01]),
        Method::Sha256 => {
            let s = Sha256::digest(&input);
            let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(&s).expect("any key length");
            mac.update(&[0x01]);
            let tag = mac.finalize().into_bytes();
            tag[..16].try_into().unwrap()
        }
    })
}

/// Global TLV tags (Table I-3).
pub const TLV_MANUFACTURER: u8 = 64;
pub const TLV_SUPPORTED_KEY_NEGOTIATION: u8 = 65;
pub const TLV_SYMMETRIC_PASSPHRASE: u8 = 69;
pub const TLV_FRAGMENTATION: u8 = 71;
/// The joiner's TLVs for the Trust Center (I.4.9), which a parent router relays in its APS
/// Update Device; it holds TLVs but never another encapsulation TLV.
pub const TLV_JOINER_ENCAPSULATION: u8 = 72;
pub const TLV_BEACON_APPENDIX_ENCAPSULATION: u8 = 73;
/// Device Capability Extension (Table I-3, defined by Zigbee Direct): a 16-bit bitmap whose
/// bit 0 marks a Zigbee Direct Virtual Device (Zigbee PRO 2023 4.6.3.2.2.4).
pub const TLV_DEVICE_CAPABILITY_EXTENSION: u8 = 76;
pub const CAPABILITY_VIRTUAL_DEVICE: u16 = 1 << 0;
/// At most this many TLVs are examined in one message.
pub const MAX_TLVS: usize = 16;

/// One TLV: a tag and its value (the length field holds the value length minus one).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tlv<'a> {
    pub tag: u8,
    pub value: &'a [u8],
}
/// Minimum value lengths of the global TLVs this stack reads; shorter ones are malformed.
fn minimum(tag: u8) -> usize {
    match tag {
        TLV_MANUFACTURER => 2,
        TLV_SUPPORTED_KEY_NEGOTIATION => 10,
        TLV_SYMMETRIC_PASSPHRASE => 16,
        TLV_FRAGMENTATION => 5,
        TLV_DEVICE_CAPABILITY_EXTENSION => 2,
        _ => 1,
    }
}
/// General TLV processing (I.2.7): every TLV complete, no duplicate tags except the
/// manufacturer-specific one, known global TLVs at least their minimum length. `None` rejects
/// the message. Unknown tags are kept for the caller to ignore.
pub fn parse(data: &[u8]) -> Option<Vec<Tlv<'_>>> {
    let mut out = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        let [tag, length, ..] = *rest else {
            return None;
        };
        let size = usize::from(length) + 1;
        let value = rest.get(2..2 + size)?;
        if out.len() >= MAX_TLVS
            || value.len() < minimum(tag)
            || (tag != TLV_MANUFACTURER && out.iter().any(|t: &Tlv| t.tag == tag))
        {
            return None;
        }
        out.push(Tlv { tag, value });
        rest = &rest[2 + size..];
    }
    Some(out)
}
/// Encode one TLV; values are 1 to 256 bytes.
pub fn encode(tag: u8, value: &[u8], out: &mut Vec<u8>) {
    assert!((1..=256).contains(&value.len()), "bounded TLV value");
    out.push(tag);
    out.push((value.len() - 1) as u8);
    out.extend_from_slice(value);
}
pub fn find<'a>(tlvs: &[Tlv<'a>], tag: u8) -> Option<&'a [u8]> {
    tlvs.iter().find(|t| t.tag == tag).map(|t| t.value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        let text = text.replace(' ', "");
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }
    fn array(text: &str) -> [u8; 32] {
        hex(text).try_into().unwrap()
    }

    /// Annex C.7: Alice initiates, Bob responds, with the published private keys and EUI-64s.
    fn vector(method: Method, psk: &[u8], g: &str, qi: &str, qr: &str, key: &str) {
        let alice = *b"AliceAliceAliceAliceAliceAliceAl";
        let bob = *b"BobBobBobBobBobBobBobBobBobBobBo";
        let (ai, ar) = (0xa0a0_0a0a_a0a0_00aa_u64, 0xb0b0_0b0b_b0b0_00bb_u64);
        assert_eq!(generator(method, psk), array(g));
        let g = generator(method, psk);
        let (pi, pr) = (public_point(alice, g), public_point(bob, g));
        assert_eq!(pi, array(qi));
        assert_eq!(pr, array(qr));
        let initiator = derive(method, psk, alice, (ai, pi), (ar, pr), pr).unwrap();
        let responder = derive(method, psk, bob, (ai, pi), (ar, pr), pi).unwrap();
        assert_eq!(initiator.to_vec(), hex(key));
        assert_eq!(responder, initiator);
    }

    #[test]
    fn speke_matches_the_published_test_vectors() {
        // C.7.1.1 and C.7.1.2: AES-MMO-128 with the well-known and another passphrase.
        vector(
            Method::AesMmo,
            WELL_KNOWN_PSK,
            "902B4485C84EC4A05944AB3442926878902B4485C84EC4A05944AB3442926878",
            "BABBC4D7856ABF561BB4378FD9FD2492C1EA16021B90D61FCE3A965B041CA259",
            "477DC05FF542AC83ADDF2B87871192DC6C596AC540C8D35AFB7EC7259A715B6C",
            "2547F3AF96391E1EBFF2A3B76D6A2929",
        );
        vector(
            Method::AesMmo,
            b"ZigBeeAlliance20",
            "DEE639E5FFF946D7B100CC5F3F9CE89CDEE639E5FFF946D7B100CC5F3F9CE89C",
            "048E8D323121963928217B2CF3C7DB23AA4E7566D969BF0ED5FCA9F1A23E0F6E",
            "0229D363E4C5E67FC4B10BE2CD98E453E86D86338E15A03A3A68A4833FE7840C",
            "63F2389B06387220964818657B47B5DB",
        );
        // C.7.2.1 and C.7.2.2: SHA-256; the second generator exceeds the field prime.
        vector(
            Method::Sha256,
            WELL_KNOWN_PSK,
            "09E8B790396F5BC0994BE44FA73CAE1A4BFEDC7A712F7B32864B45BF86F9F178",
            "02B09EDD3B8DE0884FC4E193A2AE179702F8736C79F0E2342C099C4BF5F9B277",
            "688FA2A3F0D192B4646FE662994D27CC5B6A5771BA56F33F3E8BED5E7171090F",
            "EB52E5BF6B5AC7F0A9440CAD780BB70B",
        );
        vector(
            Method::Sha256,
            b"ZigBeeAlliance20",
            "09D07B396D10C148E3DAC6DEA7DCB282BBDDEE806363A65C2B9FC9727FE2D4F0",
            "CF65215E9A4AC015AD5B1E08705424DA83946C7B807AB19FFDD03C2F6FB63758",
            "AAF727B1F79D634C21DA31E4AF39FD52629237BF53C8B203A56C4B17BB3FB551",
            "31ED3583AE1889BEB424901BCB181A99",
        );
    }

    #[test]
    fn small_order_partner_points_are_refused() {
        let g = generator(Method::Sha256, WELL_KNOWN_PSK);
        let me = [7; 32];
        let point = public_point(me, g);
        for weak in [[0u8; 32], {
            let mut one = [0u8; 32];
            one[0] = 1;
            one
        }] {
            assert!(
                derive(
                    Method::Sha256,
                    WELL_KNOWN_PSK,
                    me,
                    (1, weak),
                    (2, point),
                    weak
                )
                .is_none()
            );
        }
    }

    #[test]
    fn tlvs_follow_the_general_processing_rules() {
        let mut data = vec![];
        encode(TLV_FRAGMENTATION, &[0x34, 0x12, 0, 0x52, 0], &mut data);
        encode(
            TLV_SUPPORTED_KEY_NEGOTIATION,
            &[0x06, 0x02, 1, 2, 3, 4, 5, 6, 7, 8],
            &mut data,
        );
        encode(TLV_MANUFACTURER, &[0x5f, 0x11], &mut data);
        encode(TLV_MANUFACTURER, &[0x5f, 0x11, 9], &mut data);
        encode(200, &[1], &mut data);
        let tlvs = parse(&data).unwrap();
        assert_eq!(tlvs.len(), 5);
        assert_eq!(find(&tlvs, TLV_SUPPORTED_KEY_NEGOTIATION).unwrap()[0], 0x06);
        // A duplicate, a truncated TLV and a short known TLV reject the message.
        let mut duplicate = data.clone();
        encode(TLV_FRAGMENTATION, &[0, 0, 0, 0, 0], &mut duplicate);
        assert!(parse(&duplicate).is_none());
        assert!(parse(&data[..data.len() - 1]).is_none());
        let mut short = vec![];
        encode(TLV_SUPPORTED_KEY_NEGOTIATION, &[6, 2], &mut short);
        assert!(parse(&short).is_none());
        assert_eq!(parse(&[]).unwrap(), vec![]);
    }
}
