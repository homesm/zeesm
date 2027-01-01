//! Administrator browser password and one-time setup codes.
//!
//! The password hash is persisted with the inventory; setup codes exist only as
//! hashes in daemon memory plus a private file the host can display.
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{path::Path, time::Instant};
use subtle::ConstantTimeEq;

/// PBKDF2-HMAC-SHA256 rounds for new passwords. Needs no working memory.
pub const ROUNDS: u32 = 600_000;
pub const MIN_CHARS: usize = 10;
pub const MAX_CHARS: usize = 128;
/// Codes issued for recovery expire; the first-start code lasts until claimed or restart.
pub const RECOVERY_SECONDS: u64 = 30 * 60;
const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
pub const FILE_NAME: &str = "setup-code";

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub generation: u64,
    pub rounds: u32,
    salt: String,
    hash: String,
    pub updated_at: String,
    /// The owner chose open access: browser sessions need no password.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub open: bool,
}
impl Record {
    /// Derive a new record. Blocking: callers run it outside the actor.
    pub fn derive(password: &str, generation: u64) -> Self {
        let salt = rand::random::<[u8; 16]>();
        Self {
            generation,
            rounds: ROUNDS,
            salt: hex::encode(salt),
            hash: hex::encode(derive(password, &salt, ROUNDS)),
            updated_at: crate::model::now(),
            open: false,
        }
    }
    /// Open access keeps a generation so switching modes ends existing sessions.
    pub fn open(generation: u64) -> Self {
        Self {
            generation,
            rounds: ROUNDS,
            salt: String::new(),
            hash: String::new(),
            updated_at: crate::model::now(),
            open: true,
        }
    }
    /// Blocking constant-time verification.
    pub fn verify(&self, password: &str) -> bool {
        if self.open {
            return false;
        }
        let (Ok(salt), Ok(expected)) = (hex::decode(&self.salt), hex::decode(&self.hash)) else {
            return false;
        };
        bool::from(derive(password, &salt, self.rounds).ct_eq(&expected[..]))
    }
    pub fn validate(&self) -> Result<()> {
        if self.generation == 0
            || !(100_000..=10_000_000).contains(&self.rounds)
            || (self.open && !(self.salt.is_empty() && self.hash.is_empty()))
            || (!self.open && hex::decode(&self.salt).map_or(true, |s| s.len() != 16))
            || (!self.open && hex::decode(&self.hash).map_or(true, |h| h.len() != 32))
            || self.updated_at.len() > 40
        {
            bail!("invalid stored browser password");
        }
        Ok(())
    }
}
const IV: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];
/// Hash one 32-byte message after a precomputed 64-byte HMAC key block.
fn hmac_block(state: &[u32; 8], message: &[u8; 32]) -> [u8; 32] {
    let mut block = [0u8; 64];
    block[..32].copy_from_slice(message);
    block[32] = 0x80;
    // Total length: one key block plus 32 bytes, in bits.
    block[56..].copy_from_slice(&(96u64 * 8).to_be_bytes());
    let mut state = *state;
    sha2::block_api::compress256(&mut state, &[block]);
    let mut out = [0u8; 32];
    for (chunk, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        chunk.copy_from_slice(&word.to_be_bytes());
    }
    out
}
/// PBKDF2-HMAC-SHA256 with one 32-byte block. Iterations reuse the keyed
/// inner/outer states, two compressions each, with no allocation.
fn derive(password: &str, salt: &[u8], rounds: u32) -> [u8; 32] {
    let mut key = [0u8; 64];
    if password.len() > 64 {
        key[..32].copy_from_slice(&Sha256::digest(password.as_bytes()));
    } else {
        key[..password.len()].copy_from_slice(password.as_bytes());
    }
    let (mut inner, mut outer) = ([0u8; 64], [0u8; 64]);
    for (i, byte) in key.iter().enumerate() {
        inner[i] = byte ^ 0x36;
        outer[i] = byte ^ 0x5c;
    }
    let (mut inner_state, mut outer_state) = (IV, IV);
    sha2::block_api::compress256(&mut inner_state, &[inner]);
    sha2::block_api::compress256(&mut outer_state, &[outer]);
    let first: [u8; 32] = Sha256::new()
        .chain_update(inner)
        .chain_update(salt)
        .chain_update(1u32.to_be_bytes())
        .finalize()
        .into();
    let mut u = hmac_block(&outer_state, &first);
    let mut out = u;
    for _ in 1..rounds {
        u = hmac_block(&outer_state, &hmac_block(&inner_state, &u));
        for (o, b) in out.iter_mut().zip(u) {
            *o ^= b;
        }
    }
    out
}
pub fn acceptable(password: &str) -> bool {
    let chars = password.chars().count();
    (MIN_CHARS..=MAX_CHARS).contains(&chars)
        && password.len() <= 512
        && !password.trim().is_empty()
        && !password.chars().any(char::is_control)
}

/// What authorizes a new password or open-access record.
#[derive(Clone, Copy)]
pub enum Proof {
    /// A one-time setup code (first start or local recovery).
    Code([u8; 32]),
    /// First setup from a local-network address, before any choice exists.
    FirstLocal,
    /// The caller is the administrator and verified the current password, or open access is on.
    Current,
}
/// Whether a request's Host names the gateway by IP address or as `localhost`. A page from a
/// DNS name that its owner re-points at the gateway (DNS rebinding) passes the Origin check
/// under that name and arrives from a local address, so the code-free first choice also
/// needs a host no one else can re-point.
pub fn address_host(host: &str) -> bool {
    if let Some(rest) = host.strip_prefix('[') {
        return rest.split_once(']').is_some_and(|(address, port)| {
            address.parse::<std::net::Ipv6Addr>().is_ok()
                && (port.is_empty()
                    || port
                        .strip_prefix(':')
                        .is_some_and(|p| p.parse::<u16>().is_ok()))
        });
    }
    let name = match host.rsplit_once(':') {
        Some((name, port)) if port.parse::<u16>().is_ok() => name,
        Some(_) => return false,
        None => host,
    };
    let name = name.to_ascii_lowercase();
    name.parse::<std::net::Ipv4Addr>().is_ok()
        || name == "localhost"
        || name.ends_with(".localhost")
}
/// Loopback, private, link-local or unique-local source addresses.
pub fn local_source(address: std::net::IpAddr) -> bool {
    match address {
        std::net::IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return local_source(std::net::IpAddr::V4(v4));
            }
            let first = v6.segments()[0];
            v6.is_loopback() || (first & 0xfe00) == 0xfc00 || (first & 0xffc0) == 0xfe80
        }
    }
}

pub struct SetupCode {
    hash: [u8; 32],
    expires: Option<Instant>,
}
impl SetupCode {
    /// Return the displayable code once; only its hash is retained.
    pub fn generate(expires: Option<Instant>) -> (Self, String) {
        let bytes = rand::random::<[u8; 12]>();
        let code: String = bytes
            .iter()
            .map(|b| ALPHABET[usize::from(b & 31)] as char)
            .collect();
        let display = format!("{}-{}-{}", &code[..4], &code[4..8], &code[8..]);
        (
            Self {
                hash: hash(&code),
                expires,
            },
            display,
        )
    }
    pub fn expired(&self) -> bool {
        self.expires.is_some_and(|e| e <= Instant::now())
    }
    pub fn matches(&self, candidate: &[u8; 32]) -> bool {
        !self.expired() && bool::from(self.hash.ct_eq(candidate))
    }
}
/// Normalise user input: case, spaces and separators are ignored.
pub fn hash(code: &str) -> [u8; 32] {
    let normalized: String = code
        .chars()
        .filter(|c| !matches!(c, '-' | ' '))
        .take(64)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    Sha256::digest(normalized.as_bytes()).into()
}

/// Publish the code privately for the host's installer or device page.
pub fn write_file(data_dir: &Path, code: &str) -> Result<()> {
    use std::io::Write;
    let path = data_dir.join(FILE_NAME);
    let _ = std::fs::remove_file(&path);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&path)?;
    file.write_all(code.as_bytes())?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    Ok(())
}
pub fn remove_file(data_dir: &Path) {
    let _ = std::fs::remove_file(data_dir.join(FILE_NAME));
}

#[cfg(test)]
mod tests {
    #[test]
    fn derivation_matches_pbkdf2_hmac_sha256_vectors() {
        for (rounds, expected) in [
            (
                1,
                "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b",
            ),
            (
                2,
                "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43",
            ),
            (
                4096,
                "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a",
            ),
        ] {
            assert_eq!(
                hex::encode(super::derive("password", b"salt", rounds)),
                expected
            );
        }
        for (address, local) in [
            ("127.0.0.1", true),
            ("10.1.2.3", true),
            ("172.17.0.1", true),
            ("192.168.1.20", true),
            ("169.254.4.4", true),
            ("::1", true),
            ("fd00::1", true),
            ("fe80::1", true),
            ("::ffff:192.168.1.2", true),
            ("8.8.8.8", false),
            ("100.64.0.1", false),
            ("2001:db8::1", false),
            ("::ffff:1.1.1.1", false),
        ] {
            assert_eq!(
                super::local_source(address.parse().unwrap()),
                local,
                "{address}"
            );
        }
        for (host, address) in [
            ("127.0.0.1:8787", true),
            ("192.168.1.20", true),
            ("[::1]:8787", true),
            ("[fe80::1]", true),
            ("localhost:8091", true),
            ("LocalHost", true),
            ("gateway.localhost:80", true),
            ("zeesm.lan:8787", false),
            ("rebound.example", false),
            ("127.0.0.1.example:80", false),
            ("localhost.example", false),
            ("127.0.0.1:port", false),
            ("[::1", false),
            ("[not-an-address]:80", false),
            ("", false),
        ] {
            assert_eq!(super::address_host(host), address, "{host}");
        }
        // Keys longer than one block are hashed first.
        let long = "p".repeat(65);
        assert_ne!(
            super::derive(&long, b"salt", 2),
            super::derive(&long[..64], b"salt", 2)
        );
    }
}
