//! Zigbee security primitives: CCM* with a 32-bit MIC (security level 5), the
//! Matyas-Meyer-Oseas hash and the keyed hash used for key derivation.
use aes::{
    Aes128,
    cipher::{BlockEncrypt, KeyInit, generic_array::GenericArray},
};
use ccm::{
    Ccm,
    aead::{
        AeadInPlace,
        generic_array::typenum::{U4, U13},
    },
};

pub type Key = [u8; 16];
/// The publicly known default Trust Center link key, "ZigBeeAlliance09".
pub const DEFAULT_TC_LINK_KEY: Key = *b"ZigBeeAlliance09";
/// Security level 5 (encryption with 32-bit MIC), used for nonces and authentication data.
pub const LEVEL: u8 = 5;
pub const MIC: usize = 4;

pub const KEY_ID_DATA: u8 = 0;
pub const KEY_ID_NETWORK: u8 = 1;
pub const KEY_ID_TRANSPORT: u8 = 2;
pub const KEY_ID_LOAD: u8 = 3;

type Cipher = Ccm<Aes128, U4, U13>;

/// Nonce: source IEEE address, frame counter (both little-endian) and the security
/// control byte with the actual security level.
pub fn nonce(source: u64, counter: u32, control: u8) -> [u8; 13] {
    let mut out = [0; 13];
    out[..8].copy_from_slice(&source.to_le_bytes());
    out[8..12].copy_from_slice(&counter.to_le_bytes());
    out[12] = (control & !0x07) | LEVEL;
    out
}

/// Encrypt `payload` in place and append the MIC.
pub fn seal(key: &Key, nonce: &[u8; 13], aad: &[u8], payload: &mut Vec<u8>) {
    let cipher = Cipher::new(GenericArray::from_slice(key));
    let tag = cipher
        .encrypt_in_place_detached(GenericArray::from_slice(nonce), aad, payload)
        .expect("bounded CCM* input");
    payload.extend_from_slice(&tag);
}
/// Authenticate and decrypt `payload` (ciphertext followed by MIC) in place.
pub fn open(key: &Key, nonce: &[u8; 13], aad: &[u8], payload: &mut Vec<u8>) -> bool {
    if payload.len() < MIC {
        return false;
    }
    // The MIC is copied out on the stack and the payload shortened in place: no allocation
    // per received frame.
    let body = payload.len() - MIC;
    let mut tag = [0u8; MIC];
    tag.copy_from_slice(&payload[body..]);
    payload.truncate(body);
    let cipher = Cipher::new(GenericArray::from_slice(key));
    cipher
        .decrypt_in_place_detached(
            GenericArray::from_slice(nonce),
            aad,
            payload,
            GenericArray::from_slice(&tag),
        )
        .is_ok()
}

fn encrypt_block(key: &Key, block: &[u8; 16]) -> [u8; 16] {
    let cipher = Aes128::new(GenericArray::from_slice(key));
    let mut out = GenericArray::clone_from_slice(block);
    cipher.encrypt_block(&mut out);
    out.into()
}

/// Matyas-Meyer-Oseas hash with AES-128 and Zigbee padding (messages below 2^16 bits).
pub fn mmo(message: &[u8]) -> Key {
    assert!(message.len() < 8192, "MMO input is bounded");
    let mut padded = message.to_vec();
    padded.push(0x80);
    while padded.len() % 16 != 14 {
        padded.push(0);
    }
    padded.extend(((message.len() * 8) as u16).to_be_bytes());
    let mut hash = [0u8; 16];
    for chunk in padded.chunks(16) {
        let block: [u8; 16] = chunk.try_into().unwrap();
        let encrypted = encrypt_block(&hash, &block);
        for i in 0..16 {
            hash[i] = encrypted[i] ^ block[i];
        }
    }
    hash
}

/// Keyed hash (HMAC with the MMO hash and a 16-byte block).
pub fn hmac(key: &Key, message: &[u8]) -> Key {
    let mut inner: Vec<u8> = key.iter().map(|b| b ^ 0x36).collect();
    inner.extend_from_slice(message);
    let mut outer: Vec<u8> = key.iter().map(|b| b ^ 0x5c).collect();
    outer.extend(mmo(&inner));
    mmo(&outer)
}
/// Key used to secure APS Transport-Key commands under a link key.
pub fn key_transport_key(link: &Key) -> Key {
    hmac(link, &[0x00])
}
/// Key used to secure APS key-load commands under a link key.
pub fn key_load_key(link: &Key) -> Key {
    hmac(link, &[0x02])
}
/// The Basic Authorization Key of a Zigbee Direct Virtual Device (Zigbee Direct 1.1, 6.3.2.1):
/// KDF(s, {0x03}) with s = H(ZVD EUI-64 || network key), H the AES-MMO hash and the KDF the
/// keyed hash with it. The EUI-64 enters as it travels, least significant byte first.
pub fn basic_authorization_key(zvd: u64, network_key: &Key) -> Key {
    let mut input = zvd.to_le_bytes().to_vec();
    input.extend_from_slice(network_key);
    hmac(&mmo(&input), &[0x03])
}
/// Link key derived from an install code (code followed by its CRC-16).
pub fn install_code_key(code_with_crc: &[u8]) -> Key {
    mmo(code_with_crc)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        (0..text.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn install_code_hash_matches_the_published_example() {
        // Widely published install code example: code, CRC and derived link key.
        let key = install_code_key(&hex("83FED3407A939723A5C639B26916D505C3B5"));
        assert_eq!(key.to_vec(), hex("66B6900981E1EE3CA4206B6B861C02BB"));
    }

    #[test]
    fn ccm_star_level_5_matches_an_independent_implementation() {
        // ENC-MIC-32 with a 13-byte nonce: the vector of the NWK/security audit, recomputed
        // with OpenSSL's AES-128-CCM (4-byte tag) through Node.js crypto.
        let key: Key = hex("c0c1c2c3c4c5c6c7c8c9cacbcccdcecf").try_into().unwrap();
        let nonce: [u8; 13] = hex("acde4800000000010000000505").try_into().unwrap();
        let aad = hex("0802012000000a01050500000000");
        let mut payload = vec![0x01, 0x08, 0x2a];
        seal(&key, &nonce, &aad, &mut payload);
        assert_eq!(payload, hex("550cf4008d64b3"));
        assert!(open(&key, &nonce, &aad, &mut payload));
        assert_eq!(payload, [0x01, 0x08, 0x2a]);
        // A changed byte of the authenticated data fails the MIC.
        let mut sealed = hex("550cf4008d64b3");
        let mut tampered = aad.clone();
        tampered[0] ^= 1;
        assert!(!open(&key, &nonce, &tampered, &mut sealed));
    }

    #[test]
    fn ccm_star_round_trips_and_detects_tampering() {
        let key = DEFAULT_TC_LINK_KEY;
        let n = nonce(0x0011_2233_4455_6677, 9, 0x28);
        assert_eq!(n[12], 0x2d);
        assert_eq!(&n[..8], &[0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x00]);
        let mut payload = b"zigbee".to_vec();
        seal(&key, &n, b"header", &mut payload);
        assert_eq!(payload.len(), 6 + MIC);
        let mut copy = payload.clone();
        assert!(open(&key, &n, b"header", &mut copy));
        assert_eq!(copy, b"zigbee");
        let mut forged = payload.clone();
        forged[0] ^= 1;
        assert!(!open(&key, &n, b"header", &mut forged));
        let mut wrong_header = payload;
        assert!(!open(&key, &n, b"headex", &mut wrong_header));
    }

    #[test]
    fn the_basic_authorization_key_matches_the_zigbee_direct_vector() {
        // Zigbee Direct 1.1, B.3.1: ZVD 00:1f:ee:00:00:00:00:01, network key c0..cf.
        let network: Key = hex("c0c1c2c3c4c5c6c7c8c9cacbcccdcecf").try_into().unwrap();
        let mut input = 0x001f_ee00_0000_0001u64.to_le_bytes().to_vec();
        input.extend(network);
        assert_eq!(
            mmo(&input).to_vec(),
            hex("80c373e66e9915fcc3bf66f944e41509")
        );
        assert_eq!(
            basic_authorization_key(0x001f_ee00_0000_0001, &network).to_vec(),
            hex("5ee67adc0ba6ebd8af0cb043f2783ce9")
        );
        // Another device or network key gives another key.
        assert_ne!(
            basic_authorization_key(0x001f_ee00_0000_0002, &network),
            basic_authorization_key(0x001f_ee00_0000_0001, &network)
        );
    }

    #[test]
    fn derived_keys_differ_by_purpose() {
        let transport = key_transport_key(&DEFAULT_TC_LINK_KEY);
        let load = key_load_key(&DEFAULT_TC_LINK_KEY);
        assert_ne!(transport, load);
        assert_ne!(transport, DEFAULT_TC_LINK_KEY);
    }
}
