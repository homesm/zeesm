//! Firmware index source formats and their trust policies. A configured index URL selects its
//! format and policy: the vendors' own indexes and zigpy-ota's release channels named here are
//! read in their own formats with the policy below, and every other URL is read with the
//! general policy (HTTPS, a published size and digest) in the format its document has: the
//! Zigbee2MQTT index format (Koenkk/zigbee-OTA, an array, SHA-512), zigpy's index format (an
//! object with `firmwares`, SHA3-256) or a zigpy-ota release-channel file (an object with
//! `schemas`), which names the zigpy index to read.
//!
//! Provenance (facts only, no code copied):
//! - zigpy-ota: `https://raw.githubusercontent.com/zigpy/zigpy-ota/release/version/stable.json`
//!   (also `beta.json` and `dev.json`), inspected 2026-10-14: an object whose `schemas` member
//!   names, per schema (`zigpy_v1`, `zigpy_v2`, `z2m_v1`, `markdown_v1`), a `version` and the
//!   `url` of that release's index on `https://github.com/zigpy/zigpy-ota/releases/download/`
//!   (which redirects to GitHub's release-asset host). The `zigpy_v2` index (release 2026.10.1,
//!   112 entries) is an object whose `firmwares` array lists `binary_url` (all on
//!   `https://raw.githubusercontent.com/zigpy/zigpy-ota/<release>/images/`), `manufacturer_id`,
//!   `image_type`, `file_version`, `file_size`, `checksum` (`sha3-256:<hex>`), `release_notes`
//!   (text), `release_url`, and optionally `min_hardware_version`/`max_hardware_version`,
//!   `min_current_file_version`/`max_current_file_version`, `model_names`, `manufacturer_names`
//!   and `specificity`; several versions per device, oldest first. zigpy
//!   fb63170d520e42c77ecd73e9dfc3061f980fc20d (zigpy/ota/providers.py `ZigpyOtaProvider`,
//!   zigpy/ota/json_schemas.py `REMOTE_PROVIDER_SCHEMA`, zigpy/ota/__init__.py) reads the same
//!   files, offers the newest compatible image and prefers the more specific entry of equal
//!   versions (names before current-version bounds before hardware bounds, plus the entry's
//!   own `specificity`). The index data is published by the zigpy project under its
//!   repository's GPL-3.0 licence; zeesm reads it at run time and copies neither data nor code.
//! - IKEA: `https://fw.ota.homesmart.ikea.com/DIRIGERA/version_info.json`, inspected 2026-10-12:
//!   an array of `fw_type` 2 (Zigbee device) and 3 (hub) entries with `fw_image_type`,
//!   `fw_sha3_256` and `fw_binary_url`, whose file name carries the decimal file version as
//!   `_v<version>_`; images on the same host; manufacturer code 0x117C. The host presents a chain
//!   ending in "IKEA Home smart Root CA" (SHA-256 fingerprint
//!   2B:EE:E1:72:64:C7:97:23:CD:BA:13:6D:18:6E:91:5F:11:5B:B1:FA:06:A1:41:50:C8:55:FD:16:70:D0:FA:AC,
//!   valid to 2071-05-14), read from the server on 2026-10-12; zigpy
//!   fb63170d520e42c77ecd73e9dfc3061f980fc20d (zigpy/ota/providers.py, `Tradfri`) pins the same
//!   certificate and skips image types 8704 and 8710 after reports of bulbs failing after an
//!   update (zigpy issue 1428).
//! - SONOFF: `https://zigbee-ota.sonoff.tech/releases/upgrade.json`, inspected 2026-10-12: an
//!   array with `fw_manufacturer_id`, `fw_image_type`, `fw_file_version`, `fw_filesize`,
//!   `fw_binary_url` and `model_id`, without a checksum; the same zigpy provider list names it.
//! - LEDVANCE: `https://api.update.ledvance.com/v1/zigbee/firmwares`, inspected 2026-10-12: an
//!   object whose `firmwares` array lists `identity` (company, product, version parts),
//!   `fullName` (product/hexadecimal file version/file), `shA256`, `length` and `productName`;
//!   images are downloaded from `.../firmwares/download?Company=&Product=&Version=` as zigpy's
//!   `Ledvance` provider does.
//! - Inovelli: `https://files.inovelli.com/firmware/firmware.json`, `firmware-zha.json` and
//!   `firmware-zha-v2.json`, inspected 2026-10-14: an object whose keys are model identifiers
//!   (VZM31-SN and others; one key is empty), each an array of entries with `version` (the file
//!   version as a decimal string), `channel`, `firmware` (the image URL), `manufacturer_id`
//!   (4655) and `image_type`, several versions per model, without a checksum or size. Images
//!   are on files.inovelli.com/firmware/, inov.li and Inovelli's GitHub firmware repository
//!   (which redirects to raw.githubusercontent.com); the channel is "beta" also for images in
//!   Inovelli's Production folders. The Zigbee2MQTT index lists the newest image of each model
//!   with the same decimal file version, its size and a SHA-512. zigpy's OTA_URLs.md at
//!   fb63170d520e42c77ecd73e9dfc3061f980fc20d names `firmware-zha.json` as Inovelli's list.
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The root certificate of IKEA's firmware host, from the server's own chain (see above).
pub const IKEA_ROOT: &str = "-----BEGIN CERTIFICATE-----
MIICGDCCAZ+gAwIBAgIUdfH0KDnENv/dEcxH8iVqGGGDqrowCgYIKoZIzj0EAwMw
SzELMAkGA1UEBhMCU0UxGjAYBgNVBAoMEUlLRUEgb2YgU3dlZGVuIEFCMSAwHgYD
VQQDDBdJS0VBIEhvbWUgc21hcnQgUm9vdCBDQTAgFw0yMTA1MjYxOTAxMDlaGA8y
MDcxMDUxNDE5MDEwOFowSzELMAkGA1UEBhMCU0UxGjAYBgNVBAoMEUlLRUEgb2Yg
U3dlZGVuIEFCMSAwHgYDVQQDDBdJS0VBIEhvbWUgc21hcnQgUm9vdCBDQTB2MBAG
ByqGSM49AgEGBSuBBAAiA2IABIDRUvKGFMUu2zIhTdgfrfNcPULwMlc0TGSrDLBA
oTr0SMMV4044CRZQbl81N4qiuHGhFzCnXapZogkiVuFu7ZqSslsFuELFjc6ZxBjk
Kmud+pQM6QQdsKTE/cS06dA+P6NCMEAwDwYDVR0TAQH/BAUwAwEB/zAdBgNVHQ4E
FgQUcdlEnfX0MyZA4zAdY6CLOye9wfwwDgYDVR0PAQH/BAQDAgGGMAoGCCqGSM49
BAMDA2cAMGQCMG6mFIeB2GCFch3r0Gre4xRH+f5pn/bwLr9yGKywpeWvnUPsQ1KW
ckMLyxbeNPXdQQIwQc2YZDq/Mz0mOkoheTUWiZxK2a5bk0Uz1XuGshXmQvEg5TGy
2kVHW/Mz9/xwpy4u
-----END CERTIFICATE-----
";

pub const IKEA_INDEX: &str = "https://fw.ota.homesmart.ikea.com/DIRIGERA/version_info.json";
pub const SONOFF_INDEX: &str = "https://zigbee-ota.sonoff.tech/releases/upgrade.json";
pub const LEDVANCE_INDEX: &str = "https://api.update.ledvance.com/v1/zigbee/firmwares";
const LEDVANCE_DOWNLOAD: &str = "https://api.update.ledvance.com/v1/zigbee/firmwares/download";
/// Inovelli's complete list; `firmware-zha.json` and `firmware-zha-v2.json` share its format.
pub const INOVELLI_INDEX: &str = "https://files.inovelli.com/firmware/firmware.json";
const INOVELLI_ZHA: &str = "https://files.inovelli.com/firmware/firmware-zha.json";
const INOVELLI_ZHA_V2: &str = "https://files.inovelli.com/firmware/firmware-zha-v2.json";
/// zigpy-ota's stable release channel; `beta.json` and `dev.json` are its other channels.
pub const ZIGPY_OTA_INDEX: &str =
    "https://raw.githubusercontent.com/zigpy/zigpy-ota/release/version/stable.json";
const ZIGPY_OTA_BETA: &str =
    "https://raw.githubusercontent.com/zigpy/zigpy-ota/release/version/beta.json";
const ZIGPY_OTA_DEV: &str =
    "https://raw.githubusercontent.com/zigpy/zigpy-ota/release/version/dev.json";

/// The document a source publishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// Read in the format the document has: an array of Zigbee2MQTT entries, zigpy's index
    /// (an object with `firmwares`) or a zigpy-ota release-channel file (an object with
    /// `schemas`, naming a zigpy index).
    General,
    /// A zigpy-ota release-channel file, naming the zigpy index to read.
    ZigpyOta,
    Ikea,
    Sonoff,
    Ledvance,
    /// An object of model identifiers, each with its list of images.
    Inovelli,
}
/// How one entry of a source's list is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entries {
    /// The Zigbee2MQTT index format (Koenkk/zigbee-OTA).
    Z2m,
    /// zigpy's index format (zigpy-ota and zigpy's remote provider).
    Zigpy,
    Ikea,
    Sonoff,
    Ledvance,
    Inovelli,
}

/// What a source's entries are trusted for.
#[derive(Clone, Copy, Debug)]
pub struct Policy {
    pub format: Format,
    /// The vendor that publishes the source, for results; `None` for other sources.
    pub vendor: Option<&'static str>,
    /// Entries for other manufacturer codes are ignored; empty allows every code.
    pub manufacturers: &'static [u16],
    /// Image URLs must start with one of these; empty allows any HTTPS URL.
    pub image_prefixes: &'static [&'static str],
    /// The index a release-channel file names must start with one of these; empty allows any
    /// HTTPS URL.
    pub index_prefixes: &'static [&'static str],
    /// The only trusted root certificate for the index and its images; `None` uses the
    /// public web roots.
    pub root: Option<&'static str>,
    /// (manufacturer code, image type) pairs the source lists but that are never offered.
    pub excluded: &'static [(u16, u16)],
    /// The source publishes no checksum: a newer image is offered only when a later
    /// configured source lists the same image with a digest, which then verifies the bytes.
    pub borrowed_digest: bool,
    /// The source lists several versions per device and its newest matching entry is the
    /// device's listing; otherwise the first matching entry is.
    pub newest: bool,
}

const GENERAL: Policy = Policy {
    format: Format::General,
    vendor: None,
    manufacturers: &[],
    image_prefixes: &[],
    index_prefixes: &[],
    root: None,
    excluded: &[],
    borrowed_digest: false,
    newest: false,
};
const INOVELLI: Policy = Policy {
    format: Format::Inovelli,
    vendor: Some("Inovelli"),
    manufacturers: &[0x122f],
    image_prefixes: &[
        "https://files.inovelli.com/firmware/",
        "https://inov.li/",
        "https://github.com/InovelliUSA/Firmware/raw/",
    ],
    index_prefixes: &[],
    root: None,
    excluded: &[],
    borrowed_digest: true,
    newest: true,
};
/// zigpy-ota lists several versions per device: the newest matching one is the listing. Its
/// index and images stay in zigpy-ota's own release and repository locations.
const ZIGPY_OTA: Policy = Policy {
    format: Format::ZigpyOta,
    vendor: None,
    manufacturers: &[],
    image_prefixes: &["https://raw.githubusercontent.com/zigpy/zigpy-ota/"],
    index_prefixes: &["https://github.com/zigpy/zigpy-ota/releases/download/"],
    root: None,
    excluded: &[],
    borrowed_digest: true,
    newest: true,
};
const KNOWN: [(&str, Policy); 9] = [
    (
        IKEA_INDEX,
        Policy {
            format: Format::Ikea,
            vendor: Some("IKEA"),
            manufacturers: &[0x117c],
            image_prefixes: &["https://fw.ota.homesmart.ikea.com/files/"],
            index_prefixes: &[],
            root: Some(IKEA_ROOT),
            excluded: &[(0x117c, 8704), (0x117c, 8710)],
            borrowed_digest: false,
            newest: false,
        },
    ),
    (
        SONOFF_INDEX,
        Policy {
            format: Format::Sonoff,
            vendor: Some("SONOFF"),
            manufacturers: &[0x1286],
            image_prefixes: &["https://zigbee-ota.sonoff.tech/releases/"],
            index_prefixes: &[],
            root: None,
            excluded: &[],
            borrowed_digest: true,
            newest: false,
        },
    ),
    (
        LEDVANCE_INDEX,
        Policy {
            format: Format::Ledvance,
            vendor: Some("LEDVANCE"),
            manufacturers: &[0x1189, 0x110c],
            image_prefixes: &["https://api.update.ledvance.com/v1/zigbee/firmwares/download?"],
            index_prefixes: &[],
            root: None,
            excluded: &[],
            borrowed_digest: false,
            newest: false,
        },
    ),
    (INOVELLI_INDEX, INOVELLI),
    (INOVELLI_ZHA, INOVELLI),
    (INOVELLI_ZHA_V2, INOVELLI),
    (ZIGPY_OTA_INDEX, ZIGPY_OTA),
    (ZIGPY_OTA_BETA, ZIGPY_OTA),
    (ZIGPY_OTA_DEV, ZIGPY_OTA),
];
/// The policy of a configured index URL.
pub fn policy(url: &str) -> Policy {
    KNOWN
        .iter()
        .find(|(known, _)| *known == url)
        .map_or(GENERAL, |(_, policy)| *policy)
}
/// The vendor indexes zeesm reads in their own formats.
pub fn known() -> impl Iterator<Item = (&'static str, &'static str)> {
    KNOWN
        .iter()
        .filter_map(|(url, policy)| policy.vendor.map(|vendor| (*url, vendor)))
}

/// The checksum a source publishes for an image.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, crate::held_bytes::Held)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Digest {
    Sha512(String),
    #[serde(rename = "sha3_256")]
    Sha3_256(String),
    Sha256(String),
}
impl Digest {
    /// Lowercase hexadecimal of the expected length, or `None`.
    fn new(kind: fn(String) -> Self, hex: &str, bytes: usize) -> Option<Self> {
        (hex.len() == bytes * 2 && hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| kind(hex.to_ascii_lowercase()))
    }
    pub fn sha512(hex: &str) -> Option<Self> {
        Self::new(Self::Sha512, hex, 64)
    }
    pub fn sha3_256(hex: &str) -> Option<Self> {
        Self::new(Self::Sha3_256, hex, 32)
    }
    pub fn sha256(hex: &str) -> Option<Self> {
        Self::new(Self::Sha256, hex, 32)
    }
    /// Lowercase hexadecimal of the algorithm's length (as stored after a check).
    pub fn valid(&self) -> bool {
        let (hex, bytes) = match self {
            Self::Sha512(h) => (h, 64),
            Self::Sha3_256(h) | Self::Sha256(h) => (h, 32),
        };
        hex.len() == bytes * 2
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }
    pub fn hasher(&self) -> Hasher {
        use sha2::Digest as _;
        match self {
            Self::Sha512(_) => Hasher::Sha512(sha2::Sha512::new()),
            Self::Sha3_256(_) => Hasher::Sha3_256(sha3::Sha3_256::new()),
            Self::Sha256(_) => Hasher::Sha256(sha2::Sha256::new()),
        }
    }
    pub fn hex(&self) -> &str {
        match self {
            Self::Sha512(h) | Self::Sha3_256(h) | Self::Sha256(h) => h,
        }
    }
    pub fn algorithm(&self) -> &'static str {
        match self {
            Self::Sha512(_) => "SHA-512",
            Self::Sha3_256(_) => "SHA3-256",
            Self::Sha256(_) => "SHA-256",
        }
    }
}
pub enum Hasher {
    Sha512(sha2::Sha512),
    Sha3_256(sha3::Sha3_256),
    Sha256(sha2::Sha256),
}
impl Hasher {
    pub fn update(&mut self, bytes: &[u8]) {
        use sha2::Digest as _;
        match self {
            Self::Sha512(h) => h.update(bytes),
            Self::Sha3_256(h) => h.update(bytes),
            Self::Sha256(h) => h.update(bytes),
        }
    }
    pub fn finish(self) -> String {
        use sha2::Digest as _;
        match self {
            Self::Sha512(h) => hex::encode(h.finalize()),
            Self::Sha3_256(h) => hex::encode(h.finalize()),
            Self::Sha256(h) => hex::encode(h.finalize()),
        }
    }
}

/// One listed image in the common form every source format is read into.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Candidate {
    pub manufacturer_code: u64,
    pub image_type: u64,
    pub file_version: u64,
    pub min_file_version: Option<u64>,
    pub max_file_version: Option<u64>,
    pub hardware_min: Option<u64>,
    pub hardware_max: Option<u64>,
    /// Model identifiers the image is restricted to; empty restricts none.
    pub models: Vec<String>,
    /// Basic-cluster manufacturer names the image is restricted to.
    pub manufacturer_names: Option<Vec<String>>,
    pub size: Option<u64>,
    pub digest: Option<Digest>,
    /// The digest was present but malformed: never offered, never completed by another source.
    pub malformed_digest: bool,
    pub url: Option<String>,
    pub release_notes: Option<String>,
    /// Where a source lists several versions per device, an equal version prefers the entry
    /// with the higher rank (the more specific restrictions, then the entry's own boost).
    pub rank: i64,
}
impl Candidate {
    /// Names restrict more than current-version bounds, which restrict more than hardware
    /// bounds, as zigpy orders them; the entry's own specificity is added.
    fn ranked(mut self, boost: i64) -> Self {
        let set = |present: bool, weight: i64| if present { weight } else { 0 };
        self.rank = set(self.manufacturer_names.is_some(), 1000)
            + set(!self.models.is_empty(), 1000)
            + set(self.min_file_version.is_some(), 10)
            + set(self.max_file_version.is_some(), 10)
            + set(self.hardware_min.is_some(), 1)
            + set(self.hardware_max.is_some(), 1)
            + boost;
        self
    }
}

fn number(entry: &Value, key: &str) -> Option<u64> {
    entry.get(key).and_then(Value::as_u64)
}
fn text<'a>(entry: &'a Value, key: &str) -> Option<&'a str> {
    entry.get(key).and_then(Value::as_str)
}
fn texts(entry: &Value, key: &str) -> Option<Vec<String>> {
    entry.get(key).and_then(Value::as_array).map(|names| {
        names
            .iter()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect()
    })
}
/// Read one decoded entry in the source's format; `None` when it lists no Zigbee device image.
/// `model` is the key an Inovelli list files the entry under; other formats have none.
pub fn candidate(format: Entries, entry: &Value, model: Option<&str>) -> Option<Candidate> {
    match format {
        Entries::Z2m => {
            let sha512 = text(entry, "sha512");
            let digest = sha512.and_then(Digest::sha512);
            Some(Candidate {
                manufacturer_code: number(entry, "manufacturerCode")?,
                image_type: number(entry, "imageType")?,
                file_version: number(entry, "fileVersion")?,
                min_file_version: number(entry, "minFileVersion"),
                max_file_version: number(entry, "maxFileVersion"),
                hardware_min: number(entry, "hardwareVersionMin"),
                hardware_max: number(entry, "hardwareVersionMax"),
                models: text(entry, "modelId")
                    .filter(|m| !m.is_empty())
                    .map(String::from)
                    .into_iter()
                    .collect(),
                manufacturer_names: texts(entry, "manufacturerName"),
                size: number(entry, "fileSize"),
                malformed_digest: sha512.is_some() && digest.is_none(),
                digest,
                url: text(entry, "url").map(String::from),
                release_notes: text(entry, "releaseNotes").map(String::from),
                rank: 0,
            })
        }
        Entries::Zigpy => {
            // Only SHA3-256 is published; another algorithm or bad hexadecimal is malformed.
            let checksum = text(entry, "checksum");
            let digest = checksum
                .and_then(|c| c.strip_prefix("sha3-256:"))
                .and_then(Digest::sha3_256);
            // An empty name list restricts nothing in zigpy's format.
            let names = texts(entry, "manufacturer_names").filter(|n| !n.is_empty());
            let boost = entry
                .get("specificity")
                .and_then(Value::as_i64)
                .map_or(0, |s| s.clamp(-1_000_000, 1_000_000));
            Some(
                Candidate {
                    manufacturer_code: number(entry, "manufacturer_id")?,
                    image_type: number(entry, "image_type")?,
                    file_version: number(entry, "file_version")?,
                    min_file_version: number(entry, "min_current_file_version"),
                    max_file_version: number(entry, "max_current_file_version"),
                    hardware_min: number(entry, "min_hardware_version"),
                    hardware_max: number(entry, "max_hardware_version"),
                    models: texts(entry, "model_names")
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|m| !m.is_empty())
                        .collect(),
                    manufacturer_names: names,
                    size: number(entry, "file_size"),
                    malformed_digest: checksum.is_some() && digest.is_none(),
                    digest,
                    url: text(entry, "binary_url").map(String::from),
                    // `release_notes` is text; the link is `release_url`.
                    release_notes: text(entry, "release_url").map(String::from),
                    rank: 0,
                }
                .ranked(boost),
            )
        }
        Entries::Ikea => {
            // Hub images (type 3) and anything without a Zigbee image type are skipped.
            if number(entry, "fw_type") != Some(2) {
                return None;
            }
            let url = text(entry, "fw_binary_url")?;
            let sha3 = text(entry, "fw_sha3_256");
            let digest = sha3.and_then(Digest::sha3_256);
            Some(Candidate {
                manufacturer_code: 0x117c,
                image_type: number(entry, "fw_image_type")?,
                file_version: ikea_version(url)?,
                malformed_digest: sha3.is_some() && digest.is_none(),
                digest,
                url: Some(url.into()),
                ..Candidate::default()
            })
        }
        Entries::Sonoff => Some(Candidate {
            manufacturer_code: number(entry, "fw_manufacturer_id")?,
            image_type: number(entry, "fw_image_type")?,
            file_version: number(entry, "fw_file_version")?,
            models: text(entry, "model_id")
                .filter(|m| !m.is_empty())
                .map(String::from)
                .into_iter()
                .collect(),
            size: number(entry, "fw_filesize"),
            url: text(entry, "fw_binary_url").map(String::from),
            ..Candidate::default()
        }),
        Entries::Ledvance => {
            let identity = entry.get("identity")?;
            let company = number(identity, "company")?;
            let product = number(identity, "product")?;
            let version = identity.get("version")?;
            let parts = ["major", "minor", "build", "revision"].map(|k| number(version, k));
            let [Some(major), Some(minor), Some(build), Some(revision)] = parts else {
                return None;
            };
            // `fullName` is "<product name>/<file version in hexadecimal>/<file name>".
            let file_version = text(entry, "fullName")?
                .split('/')
                .nth(1)
                .and_then(|v| u32::from_str_radix(v, 16).ok())?;
            let sha256 = text(entry, "shA256");
            let digest = sha256.and_then(Digest::sha256);
            let mut url = Url::parse(LEDVANCE_DOWNLOAD).ok()?;
            url.query_pairs_mut()
                .append_pair("Company", &company.to_string())
                .append_pair("Product", &product.to_string())
                .append_pair("Version", &format!("{major}.{minor}.{build}.{revision}"));
            Some(Candidate {
                manufacturer_code: company,
                image_type: product,
                file_version: file_version.into(),
                models: text(entry, "productName")
                    .filter(|m| !m.is_empty())
                    .map(String::from)
                    .into_iter()
                    .collect(),
                size: number(entry, "length"),
                malformed_digest: sha256.is_some() && digest.is_none(),
                digest,
                url: Some(url.into()),
                ..Candidate::default()
            })
        }
        // No checksum and no size: the image waits for another source's digest.
        Entries::Inovelli => Some(Candidate {
            manufacturer_code: number(entry, "manufacturer_id")?,
            image_type: number(entry, "image_type")?,
            file_version: decimal_version(text(entry, "version")?)?,
            models: model
                .filter(|m| !m.is_empty())
                .map(String::from)
                .into_iter()
                .collect(),
            url: Some(text(entry, "firmware")?.into()),
            ..Candidate::default()
        }),
    }
}
/// A 32-bit file version written as a decimal string ("16909060", "00000011").
fn decimal_version(text: &str) -> Option<u64> {
    (!text.is_empty() && text.len() <= 10 && text.bytes().all(|b| b.is_ascii_digit()))
        .then(|| text.parse::<u32>().ok().map(u64::from))
        .flatten()
}
/// The decimal file version in an IKEA image file name (`..._v587757105_...`).
fn ikea_version(url: &str) -> Option<u64> {
    let name = url.rsplit('/').next()?;
    let at = name.find("_v")? + 2;
    let digits = &name[at..];
    let end = digits.find('_')?;
    let version = &digits[..end];
    (!version.is_empty() && version.bytes().all(|b| b.is_ascii_digit()))
        .then(|| version.parse::<u32>().ok().map(u64::from))
        .flatten()
}

/// Whether an image URL from this source may be downloaded: the source's own image location
/// and, when the gateway names allowed hosts, one of them.
pub fn image_allowed(policy: &Policy, url: &Url, hosts: &[String]) -> bool {
    (policy.image_prefixes.is_empty()
        || policy
            .image_prefixes
            .iter()
            .any(|prefix| url.as_str().starts_with(prefix)))
        && host_allowed(url, hosts)
}
/// Whether a release-channel file of this source may name this index.
pub fn index_allowed(policy: &Policy, url: &Url) -> bool {
    policy.index_prefixes.is_empty()
        || policy
            .index_prefixes
            .iter()
            .any(|prefix| url.as_str().starts_with(prefix))
}
/// Whether a host may serve images under the gateway's allowed-host list (empty allows all).
pub fn host_allowed(url: &Url, hosts: &[String]) -> bool {
    hosts.is_empty()
        || url
            .host_str()
            .is_some_and(|host| hosts.iter().any(|h| h.eq_ignore_ascii_case(host)))
}
/// An allowed image host as configured: a lowercase DNS name or IP address, without scheme,
/// port or path.
pub fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host == host.to_ascii_lowercase()
        && Url::parse(&format!("https://{host}/")).is_ok_and(|u| {
            u.host_str() == Some(host.trim_matches(['[', ']'])) || u.host_str() == Some(host)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn known_vendor_indexes_select_their_format_and_policy() {
        assert_eq!(policy(IKEA_INDEX).format, Format::Ikea);
        assert_eq!(policy(IKEA_INDEX).root, Some(IKEA_ROOT));
        assert_eq!(policy(SONOFF_INDEX).manufacturers, &[0x1286]);
        assert_eq!(policy(LEDVANCE_INDEX).format, Format::Ledvance);
        let other = policy("https://example.org/index.json");
        assert_eq!(other.format, Format::General);
        assert!(other.vendor.is_none() && other.image_prefixes.is_empty());
        assert!(!other.borrowed_digest && !other.newest);
        // Inovelli's three lists share one format and policy.
        for url in [INOVELLI_INDEX, INOVELLI_ZHA, INOVELLI_ZHA_V2] {
            let inovelli = policy(url);
            assert_eq!(inovelli.format, Format::Inovelli, "{url}");
            assert_eq!(inovelli.manufacturers, &[0x122f]);
            assert!(inovelli.borrowed_digest && inovelli.newest);
        }
        assert!(policy(SONOFF_INDEX).borrowed_digest && !policy(SONOFF_INDEX).newest);
        assert_eq!(
            policy("https://files.inovelli.com/firmware/other.json").format,
            Format::General
        );
        assert_eq!(known().count(), 6);
        // zigpy-ota's three release channels share one policy: newest listing, its own release
        // and repository locations, digests borrowed only where an entry publishes none.
        for url in [ZIGPY_OTA_INDEX, ZIGPY_OTA_BETA, ZIGPY_OTA_DEV] {
            let zigpy = policy(url);
            assert_eq!(zigpy.format, Format::ZigpyOta, "{url}");
            assert!(zigpy.newest && zigpy.borrowed_digest && zigpy.vendor.is_none());
            assert_eq!(
                zigpy.index_prefixes,
                &["https://github.com/zigpy/zigpy-ota/releases/download/"]
            );
            assert_eq!(
                zigpy.image_prefixes,
                &["https://raw.githubusercontent.com/zigpy/zigpy-ota/"]
            );
        }
        assert_eq!(
            policy("https://raw.githubusercontent.com/zigpy/zigpy-ota/release/version/other.json")
                .format,
            Format::General
        );
    }

    #[test]
    fn zigpy_entries_carry_sha3_checksums_ranges_name_lists_and_their_rank() {
        // An entry of zigpy-ota's zigpy_v2 index (release 2026.10.1).
        let entry = json!({"binary_url":"https://raw.githubusercontent.com/zigpy/zigpy-ota/2026.10.1/images/sonoff/1286-000B-00002103_7c4a33.ota",
            "manufacturer_id":4742,"image_type":11,"file_version":8451,"file_size":250_000,
            "checksum":format!("sha3-256:{}", "7C".repeat(32)),"release_notes":"- Fixes",
            "release_url":"https://github.com/zigpy/zigpy-ota/pull/40",
            "model_names":["S60ZBTPF","S60ZBTPG"],"manufacturer_names":["SONOFF"]});
        let c = candidate(Entries::Zigpy, &entry, None).unwrap();
        assert_eq!(
            (c.manufacturer_code, c.image_type, c.file_version, c.size),
            (0x1286, 11, 8451, Some(250_000))
        );
        assert_eq!(c.digest, Some(Digest::Sha3_256("7c".repeat(32))));
        assert_eq!(c.models, ["S60ZBTPF", "S60ZBTPG"]);
        assert_eq!(c.manufacturer_names, Some(vec!["SONOFF".to_string()]));
        // The link is the release URL; the text notes are not a link.
        assert_eq!(
            c.release_notes.as_deref(),
            Some("https://github.com/zigpy/zigpy-ota/pull/40")
        );
        assert_eq!(c.rank, 2000);
        // Hardware and current-version bounds, an explicit boost and empty name lists.
        let mut bounded = entry.clone();
        let fields = bounded.as_object_mut().unwrap();
        fields.remove("model_names");
        fields.insert("manufacturer_names".into(), json!([]));
        fields.insert("min_hardware_version".into(), json!(0));
        fields.insert("max_hardware_version".into(), json!(65520));
        fields.insert("min_current_file_version".into(), json!(8000));
        fields.insert("specificity".into(), json!(5));
        let c = candidate(Entries::Zigpy, &bounded, None).unwrap();
        assert_eq!((c.hardware_min, c.hardware_max), (Some(0), Some(65520)));
        assert_eq!((c.min_file_version, c.max_file_version), (Some(8000), None));
        assert!(c.models.is_empty() && c.manufacturer_names.is_none());
        assert_eq!(c.rank, 10 + 1 + 1 + 5);
        // Another algorithm or a short digest is malformed; no checksum is no digest.
        for bad in [
            format!("sha512:{}", "7c".repeat(64)),
            "sha3-256:7c".to_string(),
            "7c".repeat(32),
        ] {
            let mut wrong = entry.clone();
            wrong["checksum"] = json!(bad);
            let c = candidate(Entries::Zigpy, &wrong, None).unwrap();
            assert!(c.digest.is_none() && c.malformed_digest, "{bad}");
        }
        let mut unsigned = entry.clone();
        unsigned.as_object_mut().unwrap().remove("checksum");
        let c = candidate(Entries::Zigpy, &unsigned, None).unwrap();
        assert!(c.digest.is_none() && !c.malformed_digest);
        // Without its identity an entry lists no image.
        for key in ["manufacturer_id", "image_type", "file_version"] {
            let mut partial = entry.clone();
            partial.as_object_mut().unwrap().remove(key);
            assert!(candidate(Entries::Zigpy, &partial, None).is_none(), "{key}");
        }
    }

    #[test]
    fn inovelli_entries_carry_the_decimal_version_and_their_model() {
        let entry = json!({"version":"16909060","channel":"beta",
            "firmware":"https://files.inovelli.com/firmware/VZM31-SN/Production/3.04/VZM31-SN_3.04.ota",
            "manufacturer_id":4655,"image_type":257});
        let c = candidate(Entries::Inovelli, &entry, Some("VZM31-SN")).unwrap();
        assert_eq!(
            (c.manufacturer_code, c.image_type, c.file_version),
            (0x122f, 257, 0x0102_0304)
        );
        assert_eq!(c.models, ["VZM31-SN"]);
        assert_eq!((c.size, c.digest, c.malformed_digest), (None, None, false));
        assert_eq!(
            c.url.as_deref(),
            Some("https://files.inovelli.com/firmware/VZM31-SN/Production/3.04/VZM31-SN_3.04.ota")
        );
        // Leading zeros are decimal digits; an empty key restricts no model.
        let mut old = entry.clone();
        old["version"] = json!("00000011");
        let c = candidate(Entries::Inovelli, &old, Some("")).unwrap();
        assert_eq!((c.file_version, c.models.is_empty()), (11, true));
        // A number, hexadecimal, signed, over-long or 33-bit version is no version.
        for bad in [
            json!(16_909_060),
            json!("0x01020304"),
            json!("-1"),
            json!("00000000001"),
            json!("4294967296"),
            json!(""),
        ] {
            let mut wrong = entry.clone();
            wrong["version"] = bad.clone();
            assert!(
                candidate(Entries::Inovelli, &wrong, Some("VZM31-SN")).is_none(),
                "{bad}"
            );
        }
        let mut unlinked = entry.clone();
        unlinked.as_object_mut().unwrap().remove("firmware");
        assert!(candidate(Entries::Inovelli, &unlinked, Some("VZM31-SN")).is_none());
        assert_eq!(
            candidate(
                Entries::Inovelli,
                &json!({"version":"4294967295","firmware":"https://inov.li/a.ota",
                "manufacturer_id":4655,"image_type":1}),
                None
            )
            .unwrap()
            .file_version,
            u64::from(u32::MAX)
        );
    }

    #[test]
    fn ikea_entries_carry_the_version_from_the_file_name_and_a_sha3_digest() {
        let entry = json!({"fw_image_type":4545,"fw_type":2,"fw_sha3_256":"D3".repeat(32),
            "fw_binary_url":"https://fw.ota.homesmart.ikea.com/files/tradfri-controller_release_prod_v604241925_abef4451.ota"});
        let c = candidate(Entries::Ikea, &entry, None).unwrap();
        assert_eq!(
            (c.manufacturer_code, c.image_type, c.file_version),
            (0x117c, 4545, 604_241_925)
        );
        assert_eq!(c.digest, Some(Digest::Sha3_256("d3".repeat(32))));
        assert_eq!(c.size, None);
        // The hub image and an unparsable version are not device images.
        let hub = json!({"fw_type":3,"fw_binary_url":"https://fw.ota.homesmart.ikea.com/files/DIRIGERA_release_prod_v2.975.3_x.raucb"});
        assert!(candidate(Entries::Ikea, &hub, None).is_none());
        let unnamed = json!({"fw_image_type":1,"fw_type":2,"fw_sha3_256":"00".repeat(32),"fw_binary_url":"https://fw.ota.homesmart.ikea.com/files/plain.ota"});
        assert!(candidate(Entries::Ikea, &unnamed, None).is_none());
        let short = json!({"fw_image_type":1,"fw_type":2,"fw_sha3_256":"00","fw_binary_url":"https://fw.ota.homesmart.ikea.com/files/a_v1_b.ota"});
        assert!(
            candidate(Entries::Ikea, &short, None)
                .unwrap()
                .malformed_digest
        );
    }

    #[test]
    fn sonoff_and_ledvance_entries_are_read_with_model_restrictions() {
        let sonoff = json!({"fw_binary_url":"https://zigbee-ota.sonoff.tech/releases/snzb-02p_v2.2.0.ota",
            "fw_file_version":8704,"fw_filesize":260018,"fw_image_type":2055,"fw_manufacturer_id":4742,"model_id":"SNZB-02P"});
        let c = candidate(Entries::Sonoff, &sonoff, None).unwrap();
        assert_eq!(
            (c.manufacturer_code, c.image_type, c.file_version),
            (4742, 2055, 8704)
        );
        assert_eq!(
            (c.size, c.models.as_slice(), c.digest),
            (Some(260_018), &["SNZB-02P".to_string()][..], None)
        );
        let ledvance = json!({"identity":{"company":4489,"product":25,"version":{"major":0,"minor":16,"build":36,"revision":40}},
            "shA256":"FF".repeat(32),"productName":"A19 RGBW","fullName":"A19 RGBW/00102428/A19_RGBW_IMG0019_00102428-encrypted.ota","length":180052});
        let c = candidate(Entries::Ledvance, &ledvance, None).unwrap();
        assert_eq!(
            (c.manufacturer_code, c.image_type, c.file_version),
            (4489, 25, 0x0010_2428)
        );
        assert_eq!(c.digest, Some(Digest::Sha256("ff".repeat(32))));
        assert_eq!(
            c.url.as_deref(),
            Some(
                "https://api.update.ledvance.com/v1/zigbee/firmwares/download?Company=4489&Product=25&Version=0.16.36.40"
            )
        );
        assert_eq!(c.models, ["A19 RGBW"]);
    }

    #[test]
    fn image_locations_follow_the_source_and_the_allowed_hosts() {
        let ikea = policy(IKEA_INDEX);
        let own = Url::parse("https://fw.ota.homesmart.ikea.com/files/a_v1_b.ota").unwrap();
        let elsewhere = Url::parse("https://example.org/files/a_v1_b.ota").unwrap();
        assert!(image_allowed(&ikea, &own, &[]));
        assert!(!image_allowed(&ikea, &elsewhere, &[]));
        let general = policy("https://example.org/index.json");
        assert!(image_allowed(&general, &elsewhere, &[]));
        assert!(!image_allowed(
            &general,
            &elsewhere,
            &["fw.example.com".into()]
        ));
        assert!(image_allowed(&general, &elsewhere, &["example.org".into()]));
        // Inovelli's images come from its file server, short links and firmware repository.
        let inovelli = policy(INOVELLI_INDEX);
        for own in [
            "https://files.inovelli.com/firmware/VZM36/Beta/1.02/VZM36_1.02.ota",
            "https://inov.li/IRbxhx1646F/VZM36_0.04.ota",
            "https://github.com/InovelliUSA/Firmware/raw/6608d75c/Blue-Series/VZM36_1.01-Beta.ota",
        ] {
            assert!(
                image_allowed(&inovelli, &Url::parse(own).unwrap(), &[]),
                "{own}"
            );
        }
        for other in [
            "https://files.inovelli.com/other/VZM36_1.02.ota",
            "https://github.com/Someone/Firmware/raw/main/VZM36_1.02.ota",
            "https://raw.githubusercontent.com/Koenkk/zigbee-OTA/master/images/Inovelli/VZM36_1.02.ota",
        ] {
            assert!(
                !image_allowed(&inovelli, &Url::parse(other).unwrap(), &[]),
                "{other}"
            );
        }
        assert!(valid_host("raw.githubusercontent.com"));
        for bad in [
            "",
            "Example.org",
            "https://example.org",
            "example.org/x",
            "a b",
        ] {
            assert!(!valid_host(bad), "{bad}");
        }
    }

    #[test]
    fn the_pinned_ikea_root_is_the_documented_certificate() {
        use sha2::Digest as _;
        let certificates = crate::transport::pem_certificates(IKEA_ROOT.as_bytes()).unwrap();
        assert_eq!(certificates.len(), 1);
        assert_eq!(
            hex::encode(sha2::Sha256::digest(certificates[0].as_ref())),
            "2beee17264c79723cdba136d186e915f115bb1fa06a14150c855fd1670d0faac"
        );
    }

    #[test]
    fn digests_are_checked_for_their_algorithm() {
        let mut hasher = Digest::Sha3_256("0".repeat(64)).hasher();
        hasher.update(b"abc");
        // SHA3-256("abc"), FIPS 202 example.
        assert_eq!(
            hasher.finish(),
            "3a985da74fe225b2045c172d6bd390bd855f086e3e9d525b46bfe24511431532"
        );
        assert!(!Digest::Sha256("AB".repeat(32)).valid());
        assert!(Digest::Sha256("ab".repeat(32)).valid());
        assert!(Digest::sha512(&"ab".repeat(32)).is_none());
    }
}
