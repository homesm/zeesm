//! Firmware index lookups for device OTA updates: the configured index sources, a streaming
//! filter over the untrusted index JSON and verified image downloads into the existing `ota`
//! artifact staging. Nothing is fetched until a person or client asks for a check or install.
//!
//! Index entry fields of the Zigbee2MQTT format (`fileVersion`, `fileSize`, `manufacturerCode`,
//! `imageType`, `url`, `sha512`, `minFileVersion`, `maxFileVersion`, `hardwareVersionMin`,
//! `hardwareVersionMax`, `modelId`, `manufacturerName`, `releaseNotes`), the first-match rule and
//! the vendor prefix that may precede the OTA file identifier are as documented by
//! zigbee-herdsman 4320ae9432a91414c3fc023a42ad39e7d64e364f (MIT), src/controller/helpers/ota.ts
//! and src/controller/model/device.ts; no code copied. The vendor index formats and their trust
//! policies are in `ota_sources`.
use crate::{
    artifacts::{self, Kind, Metadata},
    device_events::CommandReply,
    model::{ApiError, Progress},
    ota::{Message, Update},
    ota_local,
    ota_sources::{self, Candidate, Digest, Entries, Format, Policy},
    radio::{Event, events::Sender},
};
use anyhow::{Context, ensure};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::time::Duration;
use tokio::{sync::mpsc, time::Instant};
use uuid::Uuid;

/// The public index Zigbee2MQTT uses (Koenkk/zigbee-OTA).
pub const DEFAULT_SOURCE: &str =
    "https://raw.githubusercontent.com/Koenkk/zigbee-OTA/master/index.json";
/// Configured index sources.
pub const SOURCES: usize = 4;
/// Configured allowed image hosts.
pub const HOSTS: usize = 16;
const URL_BYTES: usize = 2048;
/// Index download ceiling. The download is parsed as it arrives, so memory stays small.
pub const INDEX_BYTES: u64 = 16 * 1024 * 1024;
/// Entries read from one index.
const ENTRIES: usize = 65_536;
/// Bytes searched for the OTA file identifier when an image starts with a vendor prefix.
pub(crate) const PREFIX_BYTES: usize = 64 * 1024;
const INDEX_TIMEOUT: Duration = Duration::from_secs(60);
/// Image downloads finish within the artifact reservation lifetime.
const IMAGE_TIMEOUT: Duration = Duration::from_secs(240);
const STAGE: &str = "downloading_image";
/// Longest accepted network-wide check: identity reads of up to 1,000 devices plus the lookup.
pub const NETWORK_CHECK_MAX_MS: u64 = 30 * 60 * 1000;
/// Devices with updates listed in a network check result; the count covers all of them.
pub const UPDATES_LISTED: usize = 256;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    /// Index URLs, consulted in order after the local directories; with no local directory,
    /// an empty list disables firmware checks.
    pub index_sources: Vec<String>,
    /// Hosts firmware images may be downloaded from, redirects included; empty allows every
    /// host a source names (vendor sources keep their own image location either way).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub image_hosts: Vec<String>,
    /// Absolute paths of directories on the gateway whose OTA files a check offers, read only
    /// when a check runs and before the index sources.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub local_directories: Vec<String>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            index_sources: vec![DEFAULT_SOURCE.into()],
            image_hosts: vec![],
            local_directories: vec![],
        }
    }
}
impl Settings {
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
    /// Whether any update source is configured.
    pub fn enabled(&self) -> bool {
        !self.index_sources.is_empty() || !self.local_directories.is_empty()
    }
    /// Whether the source a checked image came from (an index URL, or a local directory's
    /// `file:` URL) is still configured.
    pub fn configured(&self, source: &str) -> bool {
        self.index_sources.iter().any(|s| s == source)
            || self
                .local_directories
                .iter()
                .any(|d| ota_local::url(d).is_some_and(|url| url.as_str() == source))
    }
    pub fn validate(&self) -> anyhow::Result<()> {
        ensure!(
            self.local_directories.len() <= ota_local::DIRECTORIES,
            "at most four local firmware directories can be configured"
        );
        for (i, directory) in self.local_directories.iter().enumerate() {
            ota_local::validate(directory)?;
            ensure!(
                !self.local_directories[..i].contains(directory),
                "duplicate local firmware directory"
            );
        }
        ensure!(
            self.index_sources.len() <= SOURCES,
            "at most four firmware index sources can be configured"
        );
        for (i, source) in self.index_sources.iter().enumerate() {
            source_url(source)?;
            ensure!(
                !self.index_sources[..i].contains(source),
                "duplicate firmware index source"
            );
        }
        ensure!(
            self.image_hosts.len() <= HOSTS,
            "at most sixteen firmware image hosts can be allowed"
        );
        for (i, host) in self.image_hosts.iter().enumerate() {
            ensure!(
                ota_sources::valid_host(host),
                "firmware image hosts are lowercase host names or addresses without a scheme, port or path"
            );
            ensure!(
                !self.image_hosts[..i].contains(host),
                "duplicate firmware image host"
            );
        }
        Ok(())
    }
}

fn loopback(url: &Url) -> bool {
    url.host_str().is_some_and(|h| {
        h.trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
    })
}
/// HTTPS, or plain HTTP to a literal loopback address when `local` allows it.
fn allowed(url: &Url, local: bool) -> bool {
    url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && url.host_str().is_some()
        && (url.scheme() == "https" || (local && url.scheme() == "http" && loopback(url)))
}
/// A configured index source: a canonical HTTPS URL, or literal-loopback HTTP for tests.
pub fn source_url(url: &str) -> anyhow::Result<Url> {
    let parsed = Url::parse(url).context("firmware index URL is invalid")?;
    ensure!(
        url.len() <= URL_BYTES && parsed.as_str() == url && allowed(&parsed, true),
        "firmware index sources must be canonical HTTPS URLs; plain HTTP is accepted only for a loopback address"
    );
    Ok(parsed)
}
/// An image URL from an index: HTTPS, or loopback HTTP only when the index itself was.
pub fn image_url(url: &str, index: &Url) -> Option<Url> {
    let parsed = Url::parse(url).ok()?;
    (url.len() <= URL_BYTES && allowed(&parsed, index.scheme() == "http")).then_some(parsed)
}
/// Why an image URL of a source cannot be offered, if it cannot.
fn image_refusal(
    url: &str,
    index: &Url,
    policy: &Policy,
    hosts: &[String],
) -> Result<Url, &'static str> {
    let parsed = image_url(url, index).ok_or("insecure_image_url")?;
    if ota_sources::image_allowed(policy, &parsed, hosts) {
        Ok(parsed)
    } else {
        Err("image_host_not_allowed")
    }
}

/// What the device reports about its running image (Query Next Image or OTA attributes).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Identity {
    pub manufacturer_code: u16,
    pub image_type: u16,
    pub file_version: u32,
    pub hardware_version: Option<u16>,
}
/// One device to look up, with the Basic-cluster names an entry may be restricted to, or
/// the reason it cannot be looked up.
#[derive(Clone, Debug)]
pub struct Device {
    pub resource: Uuid,
    pub identity: Result<Identity, &'static str>,
    pub model: String,
    pub manufacturer: String,
    /// For local images whose OTA header names one device.
    pub ieee: Option<String>,
}
/// The listed image a check found, retained in its result so an install downloads exactly it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, crate::held_bytes::Held)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub file_version: u32,
    /// The published size; IKEA's index publishes none, and the download is then bounded by
    /// the 32 MiB image limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    pub url: String,
    pub digest: Digest,
    pub index_url: String,
    /// Another configured source that published the digest of this same image, for a source
    /// that publishes none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_notes_url: Option<String>,
}
impl Entry {
    /// Recheck an entry read back from a retained check result against the current allowed
    /// hosts; returns the image URL. A local image is a file directly in its directory, with
    /// the size and SHA-256 the check read; the allowed hosts do not apply to it.
    pub fn validate(&self, hosts: &[String]) -> anyhow::Result<Url> {
        if self.index_url.starts_with("file:") {
            let url = ota_local::image_url(&self.index_url, &self.url)?;
            ensure!(
                self.size
                    .is_some_and(|s| s > 0 && s <= Kind::Ota.max_bytes())
                    && matches!(self.digest, Digest::Sha256(_))
                    && self.digest.valid()
                    && self.digest_source.is_none(),
                "invalid checked firmware image"
            );
            return Ok(url);
        }
        let index = source_url(&self.index_url)?;
        let policy = ota_sources::policy(&self.index_url);
        let url = image_refusal(&self.url, &index, &policy, hosts)
            .map_err(|code| anyhow::anyhow!(reason(code)))?;
        ensure!(
            self.size
                .is_none_or(|s| s > 0 && s <= Kind::Ota.max_bytes())
                && self.digest.valid(),
            "invalid checked firmware image"
        );
        if let Some(source) = &self.digest_source {
            source_url(source)?;
        }
        Ok(url)
    }
}
#[derive(Clone, Debug, Serialize)]
pub enum Finding {
    /// The device runs the newest listed version, or a newer one.
    Current,
    /// A newer image; its full entry is kept only for a single-device check.
    Available {
        file_version: u32,
        size: Option<u64>,
        entry: Option<Box<Entry>>,
    },
    Unknown(&'static str),
}
#[derive(Clone, Debug, Serialize)]
pub struct Outcome {
    pub resource: Uuid,
    pub identity: Option<Identity>,
    pub finding: Finding,
}
#[derive(Clone, Debug, Serialize)]
pub struct Source {
    pub url: String,
    pub failure: Option<&'static str>,
    /// A local directory: its configured path and, when it was read, what it held.
    pub local: Option<Local>,
}
#[derive(Clone, Debug, Serialize)]
pub struct Local {
    pub directory: String,
    pub summary: Option<ota_local::Summary>,
}
#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub outcomes: Vec<Outcome>,
    pub sources: Vec<Source>,
}
impl Report {
    /// Owned bytes, for the coordinator event budget.
    pub fn cost(&self) -> usize {
        self.outcomes.capacity() * std::mem::size_of::<Outcome>()
            + self
                .outcomes
                .iter()
                .map(|o| match &o.finding {
                    Finding::Available { entry: Some(e), .. } => {
                        std::mem::size_of::<Entry>()
                            + e.url.capacity()
                            + e.digest.hex().len()
                            + e.index_url.capacity()
                            + e.digest_source.as_ref().map_or(0, String::capacity)
                            + e.release_notes_url.as_ref().map_or(0, String::capacity)
                    }
                    _ => 0,
                })
                .sum::<usize>()
            + self
                .sources
                .iter()
                .map(|s| {
                    64 + s.url.capacity()
                        + s.local
                            .as_ref()
                            .map_or(0, |l| std::mem::size_of::<Local>() + l.directory.capacity())
                })
                .sum::<usize>()
    }
}

/// Plain explanation of why a device could not be checked or updated.
pub fn reason(code: &str) -> &'static str {
    match code {
        "no_source" => "No update source is configured.",
        "source_unreachable" => "The update source could not be reached.",
        "source_invalid" => "The update source sent a list that could not be read.",
        "source_too_large" => "The update source sent a list that is too large.",
        "not_listed" => "The update source lists no firmware for this device.",
        "hardware_version_unknown" => {
            "The listed firmware is for specific hardware versions, and this device has not reported its hardware version."
        }
        "image_unverifiable" => {
            "The listed firmware has no published checksum or size, so it cannot be verified."
        }
        "image_too_large" => "The listed firmware is larger than the 32 MiB limit.",
        "insecure_image_url" => {
            "The listed firmware is only offered over an unencrypted connection."
        }
        "image_host_not_allowed" => {
            "The listed firmware is offered from a server that is not allowed for this update source."
        }
        "image_excluded" => {
            "The update source's firmware for this device type is not offered because devices failed after installing it."
        }
        "ota_unsupported" => "This device does not support wireless firmware updates.",
        "device_unreachable" => {
            "The device did not answer. Battery devices may be asleep: wake the device and check again."
        }
        "version_unknown" => "The device did not report its firmware version.",
        "network_unavailable" => "Start the network so the device's firmware version can be read.",
        "time_limit" => "The check ran out of time before this device was read.",
        "directory_missing" => "A firmware folder configured on the gateway does not exist.",
        "directory_unreadable" => {
            "A firmware folder configured on the gateway, or a file in it, could not be read."
        }
        "directory_too_large" => {
            "A firmware folder configured on the gateway holds more than 256 entries; it is not read."
        }
        _ => "The check did not finish.",
    }
}
pub fn reason_json(code: &str) -> Value {
    json!({"code":code,"message":reason(code)})
}
fn sources_json(sources: &[Source]) -> Value {
    Value::Array(
        sources
            .iter()
            .map(|s| {
                let mut value = match s.failure {
                    None => json!({"url":s.url,"status":"checked"}),
                    Some(code) => {
                        json!({"url":s.url,"status":"failed","reason":reason_json(code)})
                    }
                };
                if let Some(vendor) = ota_sources::policy(&s.url).vendor {
                    value["vendor"] = json!(vendor);
                }
                if let Some(local) = &s.local {
                    value["directory"] = json!(local.directory);
                    if let Some(summary) = &local.summary {
                        value["images"] = json!(summary.images);
                        value["ignored"] = summary.ignored();
                    }
                }
                value
            })
            .collect(),
    )
}
/// The result of a single-device check; an available image carries everything an install needs.
pub fn device_result(report: &Report) -> Value {
    let Some(outcome) = report.outcomes.first() else {
        return json!({"status":"unknown","reason":reason_json("not_checked"),"sources":sources_json(&report.sources)});
    };
    let mut value = json!({"resource_id":outcome.resource,"sources":sources_json(&report.sources)});
    if let Some(identity) = outcome.identity {
        value["current"] = json!(identity);
    }
    match &outcome.finding {
        Finding::Current => value["status"] = json!("up_to_date"),
        Finding::Available { entry, .. } => {
            value["status"] = json!("update_available");
            value["image"] = json!(entry);
            if let Some(vendor) = entry
                .as_ref()
                .and_then(|e| ota_sources::policy(&e.index_url).vendor)
            {
                value["image"]["vendor"] = json!(vendor);
            }
            // A local image names the configured directory it is in, as the person typed it.
            if let Some(directory) = entry.as_ref().and_then(|e| {
                report
                    .sources
                    .iter()
                    .find(|s| s.url == e.index_url)
                    .and_then(|s| s.local.as_ref())
            }) {
                value["image"]["directory"] = json!(directory.directory);
            }
        }
        Finding::Unknown(code) => {
            value["status"] = json!("unknown");
            value["reason"] = reason_json(code);
        }
    }
    value
}
/// The compact result of a network check: counts, reasons and the devices with updates.
/// Every entry is bounded, so the result fits one operation record at the device limit.
pub fn network_result(report: &Report) -> Value {
    let (mut current, mut available, mut unknown) = (0usize, 0usize, 0usize);
    let mut reasons = serde_json::Map::new();
    let mut updates = vec![];
    for outcome in &report.outcomes {
        match &outcome.finding {
            Finding::Current => current += 1,
            Finding::Available {
                file_version, size, ..
            } => {
                available += 1;
                if updates.len() < UPDATES_LISTED {
                    updates.push(json!({"resource_id":outcome.resource,
                        "from":outcome.identity.map(|i| i.file_version),"to":file_version,"size":size}));
                }
            }
            Finding::Unknown(code) => {
                unknown += 1;
                let count = reasons.get(*code).and_then(Value::as_u64).unwrap_or(0);
                reasons.insert((*code).to_owned(), json!(count + 1));
            }
        }
    }
    json!({"checked":report.outcomes.len(),"up_to_date":current,"update_available":available,
        "unknown":unknown,"unknown_reasons":reasons,"updates_truncated":available > updates.len(),
        "updates":updates,"sources":sources_json(&report.sources)})
}

/// A device with a known identity, as the index filter sees it.
#[derive(Clone)]
pub(crate) struct Matchable {
    pub identity: Identity,
    pub model: String,
    pub manufacturer: String,
    /// The device's IEEE address, for images an OTA header addresses to one device.
    pub ieee: Option<String>,
}
type Found = Option<(u32, Result<Entry, &'static str>)>;
/// A newer image from a source that publishes no checksum, waiting for a later source to list
/// the same image with one.
#[derive(Clone)]
struct Pending {
    file_version: u32,
    /// The size the source published, which the other source must match; Inovelli publishes
    /// none, and the other source's size then bounds the download.
    size: Option<u64>,
    url: String,
    index_url: String,
}
/// First matching entry per device (its version and the entry, or why it cannot be offered),
/// whether an entry was passed over only because the hardware version is unknown, whether a
/// local image that is not newer listed the device, the unverified images waiting for a
/// digest and, while a source that lists several versions per device is read, its newest
/// matching entry so far.
#[derive(Clone)]
pub(crate) struct Scanned {
    found: Vec<Found>,
    hardware: Vec<bool>,
    listed: Vec<bool>,
    pending: Vec<Option<Pending>>,
    best: Vec<Option<Box<Candidate>>>,
}
impl Scanned {
    fn new(devices: usize) -> Self {
        Self {
            found: vec![None; devices],
            hardware: vec![false; devices],
            listed: vec![false; devices],
            pending: vec![None; devices],
            best: vec![None; devices],
        }
    }
}
/// How one source is read: its policy and the gateway's allowed image hosts.
struct Lookup<'a> {
    devices: &'a [Matchable],
    /// The configured source; the document read may be an index its release channel names.
    source: &'a Url,
    /// The document is the index a release-channel file named.
    named: bool,
    policy: Policy,
    hosts: &'a [String],
    /// Entries decoded so far, across every list of a keyed source.
    entries: std::cell::Cell<usize>,
}
/// What a document gave: the entries' findings, or the index its release channel names.
enum Parsed {
    Scanned(Scanned),
    Named(String, Scanned),
}
/// The schemas a zigpy-ota release-channel file names; only zigpy's v2 index is read.
#[derive(Deserialize)]
struct Channel {
    zigpy_v2: Option<NamedIndex>,
}
#[derive(Deserialize)]
struct NamedIndex {
    url: String,
}
struct Scan<'a> {
    lookup: &'a Lookup<'a>,
    scanned: Scanned,
    /// The entries' format inside a list; `None` at the document's top level.
    entries: Option<Entries>,
    /// The model identifier an Inovelli list files the entries under.
    model: Option<&'a str>,
}
impl Scan<'_> {
    /// The format of the entries in a document's top-level array, if the source has one.
    fn top_level_entries(&self) -> Option<Entries> {
        match self.lookup.policy.format {
            _ if self.lookup.named => None,
            Format::General => Some(Entries::Z2m),
            Format::Ikea => Some(Entries::Ikea),
            Format::Sonoff => Some(Entries::Sonoff),
            Format::ZigpyOta | Format::Ledvance | Format::Inovelli => None,
        }
    }
}
/// The document: an array of entries (most formats), an object with the entries under
/// `firmwares` (zigpy's format and LEDVANCE), an object of lists by model identifier (Inovelli)
/// or a release-channel file naming the index (zigpy-ota).
impl<'de> serde::de::Visitor<'de> for Scan<'_> {
    type Value = Parsed;
    fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
        formatter.write_str("firmware index entries")
    }
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Parsed, A::Error> {
        let Some(format) = self.entries.or_else(|| self.top_level_entries()) else {
            return Err(serde::de::Error::custom("expected an object"));
        };
        let Scan {
            lookup,
            mut scanned,
            model,
            ..
        } = self;
        // One entry is decoded at a time and dropped unless it matches a device.
        while let Some(entry) = seq.next_element::<Value>()? {
            lookup.entries.set(lookup.entries.get() + 1);
            if lookup.entries.get() > ENTRIES {
                return Err(serde::de::Error::custom("too many index entries"));
            }
            if let Some(candidate) = ota_sources::candidate(format, &entry, model) {
                // zigpy's format lists several versions per device wherever it is published.
                let newest = lookup.policy.newest || format == Entries::Zigpy;
                consider(&candidate, lookup, &mut scanned, newest);
            }
        }
        Ok(Parsed::Scanned(scanned))
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Parsed, A::Error> {
        if self.entries.is_some() {
            return Err(serde::de::Error::custom("expected a list of entries"));
        }
        let Scan {
            lookup, scanned, ..
        } = self;
        let format = lookup.policy.format;
        // A release channel names an index of zigpy's format; that index is not a channel.
        let (firmwares, schemas) = match format {
            _ if lookup.named => (Some(Entries::Zigpy), false),
            Format::General => (Some(Entries::Zigpy), true),
            Format::ZigpyOta => (None, true),
            Format::Ledvance => (Some(Entries::Ledvance), false),
            Format::Inovelli => {
                let mut scanned = scanned;
                while let Some(model) = map.next_key::<String>()? {
                    scanned = map
                        .next_value_seed(Seed {
                            lookup,
                            scanned,
                            entries: Entries::Inovelli,
                            model: Some(&model),
                        })
                        .map(|parsed| match parsed {
                            Parsed::Scanned(scanned) | Parsed::Named(_, scanned) => scanned,
                        })?;
                }
                return Ok(Parsed::Scanned(scanned));
            }
            Format::Ikea | Format::Sonoff => {
                return Err(serde::de::Error::custom("expected an array of entries"));
            }
        };
        let (mut scanned, mut result) = (Some(scanned), None);
        while let Some(key) = map.next_key::<String>()? {
            match (key.as_str(), firmwares, scanned.take()) {
                ("firmwares", Some(entries), Some(unread)) => {
                    result = Some(map.next_value_seed(Seed {
                        lookup,
                        scanned: unread,
                        entries,
                        model: None,
                    })?);
                }
                ("schemas", _, Some(unread)) if schemas => {
                    let channel = map.next_value::<Channel>()?;
                    let named = channel
                        .zigpy_v2
                        .ok_or_else(|| serde::de::Error::custom("no zigpy_v2 index"))?;
                    result = Some(Parsed::Named(named.url, unread));
                }
                (_, _, unread) => {
                    scanned = unread;
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
        }
        result.ok_or_else(|| serde::de::Error::custom("no firmware list"))
    }
}
struct Seed<'a> {
    lookup: &'a Lookup<'a>,
    scanned: Scanned,
    entries: Entries,
    model: Option<&'a str>,
}
impl<'de> serde::de::DeserializeSeed<'de> for Seed<'_> {
    type Value = Parsed;
    fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<Parsed, D::Error> {
        d.deserialize_seq(Scan {
            lookup: self.lookup,
            scanned: self.scanned,
            entries: Some(self.entries),
            model: self.model,
        })
    }
}
fn consider(entry: &Candidate, lookup: &Lookup, scanned: &mut Scanned, newest: bool) {
    let policy = &lookup.policy;
    if !policy.manufacturers.is_empty()
        && !policy
            .manufacturers
            .iter()
            .any(|m| u64::from(*m) == entry.manufacturer_code)
    {
        return;
    }
    let Ok(version) = u32::try_from(entry.file_version) else {
        return;
    };
    for (i, device) in lookup.devices.iter().enumerate() {
        let id = device.identity;
        if u64::from(id.manufacturer_code) != entry.manufacturer_code
            || u64::from(id.image_type) != entry.image_type
        {
            continue;
        }
        // A later source may publish the checksum of an image an earlier one listed without:
        // the same image, the same size where the earlier source published one.
        if scanned.found[i].is_none()
            && let Some(pending) = &scanned.pending[i]
            && pending.index_url != lookup.source.as_str()
        {
            if pending.file_version == version
                && pending.size.is_none_or(|size| entry.size == Some(size))
                && let Some(size) = entry
                    .size
                    .filter(|size| *size > 0 && *size <= Kind::Ota.max_bytes())
                && let Some(digest) = entry.digest.clone()
                && let Some(pending) = scanned.pending[i].take()
            {
                scanned.found[i] = Some((
                    version,
                    Ok(Entry {
                        file_version: version,
                        size: Some(size),
                        url: pending.url,
                        digest,
                        index_url: pending.index_url,
                        digest_source: Some(lookup.source.to_string()),
                        release_notes_url: None,
                    }),
                ));
            }
            continue;
        }
        if scanned.found[i].is_some() {
            continue;
        }
        let current = u64::from(id.file_version);
        if entry.min_file_version.is_some_and(|m| current < m)
            || entry.max_file_version.is_some_and(|m| current > m)
            || (!entry.models.is_empty() && !entry.models.contains(&device.model))
            || entry
                .manufacturer_names
                .as_ref()
                .is_some_and(|n| !n.contains(&device.manufacturer))
        {
            continue;
        }
        if entry.hardware_min.is_some() || entry.hardware_max.is_some() {
            let Some(hardware) = id.hardware_version.map(u64::from) else {
                scanned.hardware[i] = true;
                continue;
            };
            if entry.hardware_min.is_some_and(|m| hardware < m)
                || entry.hardware_max.is_some_and(|m| hardware > m)
            {
                continue;
            }
        }
        // A source with several versions per device keeps its newest matching entry, the more
        // specific of equal versions, until the whole source is read (`settle`).
        if newest {
            if entry.url.is_some()
                && scanned.best[i].as_ref().is_none_or(|best| {
                    entry.file_version > best.file_version
                        || (entry.file_version == best.file_version && entry.rank > best.rank)
                })
            {
                scanned.best[i] = Some(Box::new(entry.clone()));
            }
            continue;
        }
        // An image without a checksum from a source that publishes none waits for another
        // source to list the same image with one; an older or equal one settles the device.
        if version > id.file_version
            && entry.digest.is_none()
            && !entry.malformed_digest
            && policy.borrowed_digest
            && let (Some(size), Some(url)) = (entry.size, &entry.url)
            && size > 0
            && size <= Kind::Ota.max_bytes()
        {
            match image_refusal(url, lookup.source, policy, lookup.hosts) {
                Ok(_) => {
                    scanned.pending[i] = Some(Pending {
                        file_version: version,
                        size: Some(size),
                        url: url.clone(),
                        index_url: lookup.source.to_string(),
                    });
                }
                Err(code) => scanned.found[i] = Some((version, Err(code))),
            }
            continue;
        }
        scanned.found[i] = Some((version, offer(entry, version, lookup)));
    }
}
/// After a source with several versions per device is read, its newest matching entry is the
/// device's listing: one that is not newer settles the device as current; a newer one without
/// a checksum waits for another source's digest when its image may be fetched from where it
/// is listed; any other is offered as the source publishes it.
fn settle(lookup: &Lookup, scanned: &mut Scanned) {
    for (i, device) in lookup.devices.iter().enumerate() {
        let Some(newest) = scanned.best[i].take() else {
            continue;
        };
        // An earlier source's image completed by this source's digest decided the device.
        if scanned.found[i].is_some() {
            continue;
        }
        let Ok(version) = u32::try_from(newest.file_version) else {
            continue;
        };
        if version <= device.identity.file_version {
            // Never offered: `decide` reads a listed version that is not newer as current.
            scanned.found[i] = Some((version, Err("image_unverifiable")));
            continue;
        }
        if newest.digest.is_none()
            && !newest.malformed_digest
            && lookup.policy.borrowed_digest
            && let Some(url) = &newest.url
            && newest
                .size
                .is_none_or(|size| size > 0 && size <= Kind::Ota.max_bytes())
        {
            match image_refusal(url, lookup.source, &lookup.policy, lookup.hosts) {
                Ok(_) => {
                    scanned.pending[i] = Some(Pending {
                        file_version: version,
                        size: newest.size,
                        url: url.clone(),
                        index_url: lookup.source.to_string(),
                    });
                }
                Err(code) => scanned.found[i] = Some((version, Err(code))),
            }
            continue;
        }
        scanned.found[i] = Some((version, offer(&newest, version, lookup)));
    }
}
/// The installable form of a matching entry, or why it cannot be offered.
fn offer(entry: &Candidate, file_version: u32, lookup: &Lookup) -> Result<Entry, &'static str> {
    let policy = &lookup.policy;
    if policy
        .excluded
        .iter()
        .any(|(m, t)| u64::from(*m) == entry.manufacturer_code && u64::from(*t) == entry.image_type)
    {
        return Err("image_excluded");
    }
    let (Some(digest), Some(url)) = (entry.digest.clone(), entry.url.as_ref()) else {
        return Err("image_unverifiable");
    };
    // The general format and LEDVANCE publish sizes and require them; IKEA publishes none.
    if entry.size == Some(0) || (policy.format != Format::Ikea && entry.size.is_none()) {
        return Err("image_unverifiable");
    }
    if entry.size.is_some_and(|s| s > Kind::Ota.max_bytes()) {
        return Err("image_too_large");
    }
    image_refusal(url, lookup.source, policy, lookup.hosts)?;
    let release_notes_url = entry
        .release_notes
        .as_ref()
        .filter(|v| v.len() <= URL_BYTES && Url::parse(v).is_ok_and(|u| u.scheme() == "https"))
        .cloned();
    Ok(Entry {
        file_version,
        size: entry.size,
        url: url.clone(),
        digest,
        index_url: lookup.source.to_string(),
        digest_source: None,
        release_notes_url,
    })
}
fn parse(
    reader: impl std::io::Read,
    lookup: &Lookup,
    scanned: Scanned,
) -> serde_json::Result<Parsed> {
    let mut deserializer = serde_json::Deserializer::from_reader(std::io::BufReader::new(reader));
    let parsed = serde::Deserializer::deserialize_any(
        &mut deserializer,
        Scan {
            lookup,
            scanned,
            entries: None,
            model: None,
        },
    )?;
    deserializer.end()?;
    Ok(match parsed {
        Parsed::Scanned(mut scanned) => {
            // The newest listings a source with several versions per device left are settled.
            settle(lookup, &mut scanned);
            Parsed::Scanned(scanned)
        }
        named => named,
    })
}
/// The index a release-channel file names: HTTPS (or loopback HTTP when the channel itself
/// was), in the source's index location.
fn named_index(url: &str, source: &Url, policy: &Policy) -> Option<Url> {
    image_url(url, source).filter(|index| ota_sources::index_allowed(policy, index))
}
/// Hands downloaded chunks to the blocking JSON reader; a bounded channel applies backpressure.
struct Feed {
    receiver: mpsc::Receiver<std::io::Result<Vec<u8>>>,
    chunk: Vec<u8>,
    offset: usize,
}
impl std::io::Read for Feed {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        while self.offset == self.chunk.len() {
            match self.receiver.blocking_recv() {
                Some(chunk) => {
                    self.chunk = chunk?;
                    self.offset = 0;
                }
                None => return Ok(0),
            }
        }
        let n = buffer.len().min(self.chunk.len() - self.offset);
        buffer[..n].copy_from_slice(&self.chunk[self.offset..self.offset + n]);
        self.offset += n;
        Ok(n)
    }
}
/// Built per request: checks and installs are rare, and an idle gateway keeps no TLS client.
/// A source with its own root certificate trusts only that root, for the index and its images.
fn client(
    local: bool,
    timeout: Duration,
    root: Option<&str>,
    hosts: Vec<String>,
) -> reqwest::Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(Duration::from_secs(10))
        .user_agent(concat!("zeesm/", env!("CARGO_PKG_VERSION")))
        // Index hosts redirect downloads; never follow a downgrade to plain HTTP or a host the
        // gateway does not allow.
        .redirect(reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= 5
                || !allowed(attempt.url(), local)
                || !ota_sources::host_allowed(attempt.url(), &hosts)
            {
                attempt.stop()
            } else {
                attempt.follow()
            }
        }));
    if let Some(root) = root {
        builder = builder
            .tls_built_in_root_certs(false)
            .add_root_certificate(reqwest::Certificate::from_pem(root.as_bytes())?);
    }
    builder.build()
}
/// Read one source: its document, and the index its release-channel file names when it is
/// one. A named index that is itself a channel file, or outside the source's index location,
/// is unreadable.
async fn fetch(
    source: &Url,
    devices: &[Matchable],
    hosts: &[String],
    scanned: Scanned,
    deadline: Instant,
) -> Result<Scanned, &'static str> {
    match document(source, source, devices, hosts, scanned, deadline).await? {
        Parsed::Scanned(scanned) => Ok(scanned),
        Parsed::Named(index, scanned) => {
            let policy = ota_sources::policy(source.as_str());
            let index = named_index(&index, source, &policy).ok_or("source_invalid")?;
            match document(&index, source, devices, hosts, scanned, deadline).await? {
                Parsed::Scanned(scanned) => Ok(scanned),
                Parsed::Named(..) => Err("source_invalid"),
            }
        }
    }
}
/// Download one document and keep only the entries matching the devices. The document itself
/// is never held: the blocking parser consumes the download as it arrives and drops it.
async fn document(
    url: &Url,
    source: &Url,
    devices: &[Matchable],
    hosts: &[String],
    scanned: Scanned,
    deadline: Instant,
) -> Result<Parsed, &'static str> {
    let unreachable = |_| "source_unreachable";
    let policy = ota_sources::policy(source.as_str());
    // Index downloads are not image downloads: the allowed image hosts do not restrict them.
    let client =
        client(url.scheme() == "http", INDEX_TIMEOUT, policy.root, vec![]).map_err(unreachable)?;
    let mut response = tokio::time::timeout_at(deadline, client.get(url.clone()).send())
        .await
        .map_err(|_| "source_unreachable")?
        .map_err(unreachable)?;
    if !response.status().is_success() {
        return Err("source_unreachable");
    }
    if response.content_length().is_some_and(|n| n > INDEX_BYTES) {
        return Err("source_too_large");
    }
    let (sender, receiver) = mpsc::channel(4);
    let named = url != source;
    let (matching, source, hosts) = (devices.to_vec(), source.clone(), hosts.to_vec());
    let parser = tokio::task::spawn_blocking(move || {
        let lookup = Lookup {
            devices: &matching,
            source: &source,
            named,
            policy,
            hosts: &hosts,
            entries: std::cell::Cell::new(0),
        };
        parse(
            Feed {
                receiver,
                chunk: Vec::new(),
                offset: 0,
            },
            &lookup,
            scanned,
        )
    });
    let mut received = 0u64;
    let streamed: Result<(), &'static str> = async {
        while let Some(chunk) = tokio::time::timeout_at(deadline, response.chunk())
            .await
            .map_err(|_| "source_unreachable")?
            .map_err(unreachable)?
        {
            received += chunk.len() as u64;
            if received > INDEX_BYTES {
                return Err("source_too_large");
            }
            // A closed parser has already failed; its result reports why.
            if sender.send(Ok(chunk.to_vec())).await.is_err() {
                break;
            }
        }
        Ok::<(), &'static str>(())
    }
    .await;
    if let Err(code) = streamed {
        let stopped = std::io::Error::other("firmware index download stopped");
        let _ = sender.send(Err(stopped)).await;
        drop(sender);
        let _ = parser.await;
        return Err(code);
    }
    drop(sender);
    match parser.await {
        Ok(Ok(parsed)) => Ok(parsed),
        _ => Err("source_invalid"),
    }
}
/// Match the devices against the images of one local directory: each device's newest matching
/// image (manufacturer code, image type, hardware range and destination from its OTA header)
/// is its listing when it is newer than the running version; one that is not newer leaves the
/// device to the index sources. Each offered image is hashed once, and its SHA-256 pins the
/// bytes an install reads.
fn local(
    directory: &str,
    devices: &[Matchable],
    mut scanned: Scanned,
    deadline: std::time::Instant,
) -> Result<(Scanned, ota_local::Summary), &'static str> {
    let source = ota_local::url(directory).ok_or("directory_unreadable")?;
    let (images, summary) = ota_local::read(std::path::Path::new(directory), deadline)?;
    let mut digests: std::collections::HashMap<usize, Result<String, &'static str>> =
        Default::default();
    for (i, device) in devices.iter().enumerate() {
        if scanned.found[i].is_some() {
            continue;
        }
        let id = device.identity;
        let mut best: Option<usize> = None;
        for (k, image) in images.iter().enumerate() {
            let header = &image.header;
            if header.manufacturer_code != id.manufacturer_code
                || header.image_type != id.image_type
                || header.destination.as_ref().is_some_and(|destination| {
                    device
                        .ieee
                        .as_ref()
                        .is_none_or(|ieee| !ieee.eq_ignore_ascii_case(destination))
                })
            {
                continue;
            }
            if let (Some(min), Some(max)) = (
                header.minimum_hardware_version,
                header.maximum_hardware_version,
            ) {
                let Some(hardware) = id.hardware_version else {
                    scanned.hardware[i] = true;
                    continue;
                };
                if hardware < min || hardware > max {
                    continue;
                }
            }
            if best.is_none_or(|b| header.file_version > images[b].header.file_version) {
                best = Some(k);
            }
        }
        let Some(k) = best else {
            continue;
        };
        let image = &images[k];
        let version = image.header.file_version;
        if version <= id.file_version {
            scanned.listed[i] = true;
            continue;
        }
        let digest = digests
            .entry(k)
            .or_insert_with(|| ota_local::hash(image, deadline))
            .clone();
        let digest = match digest {
            Ok(digest) => digest,
            Err("time_limit") => return Err("time_limit"),
            Err(code) => {
                scanned.found[i] = Some((version, Err(code)));
                continue;
            }
        };
        let url = Url::from_file_path(&image.path).map_err(|()| "directory_unreadable")?;
        scanned.found[i] = Some((
            version,
            Ok(Entry {
                file_version: version,
                size: Some(image.length),
                url: url.into(),
                digest: Digest::Sha256(digest),
                index_url: source.to_string(),
                digest_source: None,
                release_notes_url: None,
            }),
        ));
    }
    Ok((scanned, summary))
}
/// Look the devices up in the local directories, then in each configured index source in
/// order. Each source is downloaded at most once per check, and not at all once every device
/// has its first matching entry.
pub async fn check(
    settings: Settings,
    devices: Vec<Device>,
    detailed: bool,
    deadline: Instant,
) -> Report {
    let matchable: Vec<Matchable> = devices
        .iter()
        .filter_map(|d| {
            d.identity.ok().map(|identity| Matchable {
                identity,
                model: d.model.clone(),
                manufacturer: d.manufacturer.clone(),
                ieee: d.ieee.clone(),
            })
        })
        .collect();
    let mut scanned = Scanned::new(matchable.len());
    let mut checked = vec![];
    for directory in &settings.local_directories {
        let (path, devices, unread) = (directory.clone(), matchable.clone(), scanned.clone());
        let read = tokio::task::spawn_blocking(move || {
            local(&path, &devices, unread, deadline.into_std())
        })
        .await;
        let url = ota_local::url(directory).map_or_else(|| directory.clone(), String::from);
        let (failure, summary) = match read {
            Ok(Ok((next, summary))) => {
                scanned = next;
                (None, Some(summary))
            }
            Ok(Err(code)) => (Some(code), None),
            Err(_) => (Some("directory_unreadable"), None),
        };
        checked.push(Source {
            url,
            failure,
            local: Some(Local {
                directory: directory.clone(),
                summary,
            }),
        });
    }
    for source in &settings.index_sources {
        if scanned.found.iter().all(Option::is_some) {
            break;
        }
        let failure = match source_url(source) {
            Err(_) => Some("source_invalid"),
            Ok(url) => {
                // A failed source leaves the earlier findings as they were.
                match fetch(
                    &url,
                    &matchable,
                    &settings.image_hosts,
                    scanned.clone(),
                    deadline,
                )
                .await
                {
                    Ok(next) => {
                        scanned = next;
                        None
                    }
                    Err(code) => Some(code),
                }
            }
        };
        checked.push(Source {
            url: source.clone(),
            failure,
            local: None,
        });
    }
    decide(devices, scanned, checked, detailed)
}
fn decide(devices: Vec<Device>, scanned: Scanned, sources: Vec<Source>, detailed: bool) -> Report {
    let Scanned {
        mut found,
        hardware,
        listed,
        pending,
        ..
    } = scanned;
    let failure = sources.iter().find_map(|s| s.failure);
    let mut next = 0;
    let outcomes: Vec<Outcome> = devices
        .into_iter()
        .map(|device| {
            let identity = match device.identity {
                Ok(identity) => identity,
                Err(code) => {
                    return Outcome {
                        resource: device.resource,
                        identity: None,
                        finding: Finding::Unknown(code),
                    };
                }
            };
            let slot = next;
            next += 1;
            let finding = match found[slot].take() {
                Some((version, _)) if version <= identity.file_version => Finding::Current,
                Some((_, Ok(entry))) => Finding::Available {
                    file_version: entry.file_version,
                    size: entry.size,
                    entry: detailed.then(|| Box::new(entry)),
                },
                Some((_, Err(code))) => Finding::Unknown(code),
                // No later source published a checksum for the listed image.
                None if pending[slot].is_some() => Finding::Unknown("image_unverifiable"),
                None if sources.is_empty() => Finding::Unknown("no_source"),
                None => match failure {
                    Some(code) => Finding::Unknown(code),
                    // A local image that is not newer listed it, and no index lists another.
                    None if listed[slot] => Finding::Current,
                    None if hardware[slot] => Finding::Unknown("hardware_version_unknown"),
                    None => Finding::Unknown("not_listed"),
                },
            };
            Outcome {
                resource: device.resource,
                identity: Some(identity),
                finding,
            }
        })
        .collect();
    Report { outcomes, sources }
}

/// One install of a checked index image: download and stage it, then the ordinary transfer.
pub(crate) struct Install {
    pub id: Uuid,
    pub network: Uuid,
    pub ieee: String,
    pub artifact_id: Uuid,
    pub principal: String,
    pub entry: Entry,
    /// The gateway's allowed image hosts when the install started.
    pub hosts: Vec<String>,
    pub deadline: Instant,
    pub events: Sender,
    pub artifacts: artifacts::Service,
    pub lease: artifacts::Lease,
    pub buffers: tokio::sync::OwnedSemaphorePermit,
}
type Failure = (&'static str, String);
fn failure(code: &'static str, message: &str) -> Failure {
    (code, message.into())
}
fn stored(error: ApiError) -> Failure {
    (
        if error.status == 429 {
            "storage_full"
        } else {
            "storage_unavailable"
        },
        error.message,
    )
}
/// Held by the staging file jobs until their I/O ends; an abandoned download drops its
/// reservation and file.
struct Downloading {
    _buffers: tokio::sync::OwnedSemaphorePermit,
    _cleanup: artifacts::UploadGuard,
}
/// Where an installed index image came from, for the operation's result and evidence.
pub fn provenance(entry: &Entry) -> Value {
    let mut source = json!({"url":entry.url,"index_url":entry.index_url,"digest":entry.digest,
        "size":entry.size,"file_version":entry.file_version});
    if let Some(digest_source) = &entry.digest_source {
        source["digest_source"] = json!(digest_source);
    }
    if let Some(vendor) = ota_sources::policy(&entry.index_url).vendor {
        source["vendor"] = json!(vendor);
    }
    source
}
/// The download answers the device as an idle OTA server and honours cancellation in order
/// with the device's requests; the staged image then goes through the existing transfer job.
pub(crate) async fn install(task: Install, mut requests: mpsc::Receiver<Message>) {
    let Install {
        id,
        network,
        ieee,
        artifact_id,
        principal,
        entry,
        hosts,
        deadline,
        events,
        artifacts,
        lease,
        buffers,
    } = task;
    let source = provenance(&entry);
    let staged = {
        let download = tokio::time::timeout_at(
            deadline,
            download(
                &artifacts,
                artifact_id,
                &principal,
                (&entry, &hosts),
                buffers,
                (&events, id),
            ),
        );
        tokio::pin!(download);
        loop {
            tokio::select! {
                result = &mut download => break result.unwrap_or_else(|_| {
                    Err(failure("deadline_elapsed", "The firmware download did not finish before the deadline."))
                }),
                message = requests.recv() => match message {
                    Some(Message::Cancel { reply }) => {
                        let _ = reply.send(true);
                        finish(&events, network, id, "cancelled", json!({"source":source}),
                            failure("cancelled", "Cancelled before the firmware was downloaded; nothing was offered to the device.")).await;
                        return;
                    }
                    Some(Message::Command { command, reply }) => {
                        let _ = reply.send(match command.command {
                            0x01 => crate::ota::query_response(None),
                            0x03 | 0x04 => crate::ota::abort_response(),
                            _ => CommandReply::Status(0x81),
                        });
                    }
                    None => return,
                },
            }
        }
    };
    let metadata = match staged {
        Ok(metadata) => metadata,
        Err(error) => {
            finish(
                &events,
                network,
                id,
                "failed",
                json!({"source":source}),
                error,
            )
            .await;
            return;
        }
    };
    let _ = events
        .send(Event::Ota {
            network,
            id,
            update: Update::Staged {
                artifact: metadata.public(),
                provenance: source,
            },
        })
        .await;
    crate::ota::run(
        crate::ota::Job {
            id,
            network,
            ieee,
            path: artifacts.path(artifact_id),
            length: metadata.length,
            sha256: metadata.sha256,
            allow_downgrade: false,
            data: None,
            deadline,
            events,
            lease: Box::new(lease),
        },
        requests,
    )
    .await;
}
async fn finish(
    events: &Sender,
    network: Uuid,
    id: Uuid,
    status: &str,
    result: Value,
    (code, message): Failure,
) {
    let _ = events
        .send(Event::Ota {
            network,
            id,
            update: Update::Finished {
                status: status.into(),
                result,
                error: Some(json!({"code":code,"message":message})),
            },
        })
        .await;
}
/// Where the OTA file identifier starts, after any vendor prefix.
pub(crate) fn identifier(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(4)
        .position(|w| w == 0x0BEE_F11Eu32.to_le_bytes())
}
async fn write(file: &artifacts::File, digest: &mut Sha256, bytes: &[u8]) -> Result<u64, Failure> {
    for piece in bytes.chunks(artifacts::CHUNK) {
        file.write(piece).await.map_err(stored)?;
        digest.update(piece);
    }
    Ok(bytes.len() as u64)
}
/// A checked image's bytes: from its source's server, or from a local directory.
enum Body {
    Http(reqwest::Response),
    File(tokio::fs::File),
}
impl Body {
    async fn chunk(&mut self) -> Result<Option<Vec<u8>>, Failure> {
        match self {
            Self::Http(response) => response
                .chunk()
                .await
                .map(|chunk| chunk.map(|bytes| bytes.to_vec()))
                .map_err(|_| {
                    failure(
                        "download_failed",
                        "The firmware could not be downloaded from the update source.",
                    )
                }),
            Self::File(file) => {
                use tokio::io::AsyncReadExt as _;
                let mut buffer = vec![0; artifacts::CHUNK];
                let read = file.read(&mut buffer).await.map_err(|_| {
                    failure(
                        "image_changed",
                        "The firmware file could not be read from the gateway's folder; check for updates again.",
                    )
                })?;
                buffer.truncate(read);
                Ok((read > 0).then_some(buffer))
            }
        }
    }
}
/// Download, verify the published size (when the source publishes one) and digest, and stage
/// from the OTA file identifier on.
async fn download(
    service: &artifacts::Service,
    id: Uuid,
    principal: &str,
    (entry, hosts): (&Entry, &[String]),
    buffers: tokio::sync::OwnedSemaphorePermit,
    (events, operation): (&Sender, Uuid),
) -> Result<Metadata, Failure> {
    let url = entry
        .validate(hosts)
        .map_err(|e| failure("image_not_allowed", &format!("{e:#}")))?;
    let policy = ota_sources::policy(&entry.index_url);
    let unreachable = |_| {
        failure(
            "download_failed",
            "The firmware could not be downloaded from the update source.",
        )
    };
    // A local image is read from its directory: the file the check hashed, unchanged.
    let changed = || {
        failure(
            "image_changed",
            "The firmware file changed after the check; check for updates again.",
        )
    };
    let mut body = if url.scheme() == "file" {
        let path = url.to_file_path().map_err(|()| changed())?;
        let size = entry.size.ok_or_else(changed)?;
        Body::File(ota_local::open(&path, size).await.map_err(|_| changed())?)
    } else {
        let response = client(
            url.scheme() == "http",
            IMAGE_TIMEOUT,
            policy.root,
            hosts.to_vec(),
        )
        .map_err(unreachable)?
        .get(url)
        .send()
        .await
        .map_err(unreachable)?;
        if !response.status().is_success() {
            return Err(failure(
                "download_failed",
                &format!(
                    "The update source answered HTTP {}.",
                    response.status().as_u16()
                ),
            ));
        }
        Body::Http(response)
    };
    let local = matches!(body, Body::File(_));
    let oversized = || match entry.size {
        Some(_) if local => changed(),
        Some(_) => failure(
            "image_too_large",
            "The firmware is larger than its published size.",
        ),
        None => failure(
            "image_too_large",
            "The firmware is larger than the 32 MiB limit.",
        ),
    };
    // Without a published size the download is bounded by the image limit.
    let limit = entry.size.unwrap_or(Kind::Ota.max_bytes());
    let announced = match &body {
        Body::Http(response) => response.content_length(),
        Body::File(_) => None,
    };
    if announced.is_some_and(|n| n > limit) {
        return Err(oversized());
    }
    service.cleanup().await.map_err(stored)?;
    let created_at = chrono::Utc::now().timestamp();
    // The expected size is charged before any byte arrives; the digest follows the download.
    let reserved = entry.size.or(announced).unwrap_or(limit);
    service
        .store
        .artifact(artifacts::Request::Reserve(Metadata {
            artifact_id: id,
            kind: Kind::Ota,
            length: reserved,
            sha256: "0".repeat(64),
            created_at,
            expires_at: created_at + artifacts::TRANSFER_SECONDS as i64,
            principal: principal.into(),
            ready: false,
        }))
        .await
        .map_err(stored)?;
    let resources: std::sync::Arc<dyn Send + Sync> = std::sync::Arc::new(Downloading {
        _buffers: buffers,
        _cleanup: artifacts::UploadGuard {
            id,
            store: service.store.clone(),
        },
    });
    artifacts::directory(&service.directory)
        .await
        .map_err(stored)?;
    // Held until the reservation is finished: dropping the upload guard first would abandon
    // the reservation and remove the staged file before `Finish` records it.
    let file = artifacts::File::open(service.path(id), true, reserved, resources.clone())
        .await
        .map_err(stored)?;
    let (mut published, mut sha256) = (entry.digest.hasher(), Sha256::new());
    let (mut received, mut staged, mut reported) = (0u64, 0u64, 0u64);
    let mut head = Vec::new();
    let mut searching = true;
    while let Some(chunk) = body.chunk().await? {
        received += chunk.len() as u64;
        if received > reserved {
            return Err(oversized());
        }
        published.update(&chunk);
        if searching {
            head.extend_from_slice(&chunk);
            let Some(at) = identifier(&head) else {
                if head.len() > PREFIX_BYTES {
                    return Err(failure(
                        "image_invalid",
                        "The download is not a Zigbee OTA image.",
                    ));
                }
                continue;
            };
            searching = false;
            let bytes = std::mem::take(&mut head);
            staged += write(&file, &mut sha256, &bytes[at..]).await?;
        } else {
            staged += write(&file, &mut sha256, &chunk).await?;
        }
        let permille = received * 1000 / reserved;
        if permille >= reported + 50 {
            reported = permille;
            let _ = events
                .send(Event::Progress {
                    id: operation,
                    progress: Progress {
                        stage: STAGE.into(),
                        completed: permille.min(1000) as u16,
                        total: 1000,
                    },
                })
                .await;
        }
    }
    if entry.size.is_some_and(|size| received != size) {
        return Err(if local {
            changed()
        } else {
            failure(
                "image_size_mismatch",
                "The firmware size differs from its published size.",
            )
        });
    }
    if published.finish() != entry.digest.hex() {
        if local {
            return Err(changed());
        }
        return Err(failure(
            "image_mismatch",
            &format!(
                "The firmware does not match its published {} checksum.",
                entry.digest.algorithm()
            ),
        ));
    }
    if searching {
        return Err(failure(
            "image_invalid",
            "The download is not a Zigbee OTA image.",
        ));
    }
    file.sync().await.map_err(stored)?;
    drop(file);
    artifacts::sync_directory(service.directory.clone())
        .await
        .map_err(stored)?;
    service
        .store
        .artifact(artifacts::Request::Finish {
            id,
            length: staged,
            sha256: hex::encode(sha256.finalize()),
        })
        .await
        .map_err(stored)?
        .ok_or_else(|| failure("storage_unavailable", "The firmware could not be stored."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::Sha512;

    fn device(model: &str, manufacturer: &str, version: u32, hardware: Option<u16>) -> Matchable {
        Matchable {
            identity: Identity {
                manufacturer_code: 0x1234,
                image_type: 0x5678,
                file_version: version,
                hardware_version: hardware,
            },
            model: model.into(),
            manufacturer: manufacturer.into(),
            ieee: None,
        }
    }
    fn entry(version: u32, extra: Value) -> Value {
        let mut value = json!({"fileName":"a.ota","fileVersion":version,"fileSize":100,"url":"https://example.org/a.ota",
            "sha512":"AB".repeat(64),"imageType":0x5678,"manufacturerCode":0x1234,"otaHeaderString":"x","force":false});
        for (k, v) in extra.as_object().unwrap() {
            value[k] = v.clone();
        }
        value
    }
    fn lookup_scan(
        index: &str,
        list: Value,
        devices: &[Matchable],
        hosts: &[String],
        scanned: Scanned,
    ) -> serde_json::Result<Scanned> {
        let bytes = serde_json::to_vec(&list).unwrap();
        let url = Url::parse(index).unwrap();
        let lookup = Lookup {
            devices,
            source: &url,
            named: false,
            policy: ota_sources::policy(index),
            hosts,
            entries: std::cell::Cell::new(0),
        };
        match parse(bytes.as_slice(), &lookup, scanned)? {
            Parsed::Scanned(scanned) => Ok(scanned),
            Parsed::Named(..) => Err(serde::de::Error::custom("a release-channel file")),
        }
    }
    fn scan(index: Value, devices: &[Matchable]) -> Scanned {
        lookup_scan(
            "https://example.org/index.json",
            index,
            devices,
            &[],
            Scanned::new(devices.len()),
        )
        .unwrap()
    }
    fn sha512(hex: &str) -> Digest {
        Digest::sha512(hex).unwrap()
    }

    #[test]
    fn index_sources_are_https_or_loopback_http_and_image_urls_follow_their_index() {
        assert!(Settings::default().validate().is_ok());
        assert!(Settings::default().is_default());
        assert!(source_url(DEFAULT_SOURCE).is_ok());
        assert!(source_url("http://127.0.0.1:9/index.json").is_ok());
        assert!(source_url("http://[::1]:9/index.json").is_ok());
        for bad in [
            "http://example.org/index.json",
            "https://user@example.org/index.json",
            "https://example.org/index.json#x",
            "ftp://example.org/index.json",
            "HTTPS://example.org/index.json",
        ] {
            assert!(source_url(bad).is_err(), "{bad}");
        }
        let twice = Settings {
            index_sources: vec![DEFAULT_SOURCE.into(), DEFAULT_SOURCE.into()],
            image_hosts: vec![],
            local_directories: vec![],
        };
        assert!(twice.validate().is_err());
        let hosts = |hosts: &[&str]| Settings {
            index_sources: vec![],
            image_hosts: hosts.iter().map(|h| h.to_string()).collect(),
            local_directories: vec![],
        };
        assert!(
            hosts(&["raw.githubusercontent.com", "127.0.0.1"])
                .validate()
                .is_ok()
        );
        assert!(hosts(&["a.example", "a.example"]).validate().is_err());
        assert!(hosts(&["https://a.example"]).validate().is_err());
        assert!(hosts(&["h"; 17]).validate().is_err());
        let https = Url::parse(DEFAULT_SOURCE).unwrap();
        let local = Url::parse("http://127.0.0.1:9/index.json").unwrap();
        assert!(image_url("https://example.org/a.ota", &https).is_some());
        assert!(image_url("http://127.0.0.1:9/a.ota", &https).is_none());
        assert!(image_url("http://127.0.0.1:9/a.ota", &local).is_some());
        assert!(image_url("http://example.org/a.ota", &local).is_none());
    }

    #[test]
    fn entries_match_identity_ranges_model_manufacturer_and_hardware_in_index_order() {
        let devices = [
            device("lamp", "Acme", 10, None),
            device("plug", "Other", 10, Some(3)),
            device("lamp", "Acme", 50, None),
        ];
        let index = json!([
            // Restricted to another model, a later current version and a hardware range.
            entry(20, json!({"modelId":"bulb"})),
            entry(21, json!({"minFileVersion":11})),
            entry(22, json!({"hardwareVersionMin":1,"hardwareVersionMax":2})),
            entry(23, json!({"manufacturerName":["Acme"]})),
            entry(24, json!({"hardwareVersionMin":3,"hardwareVersionMax":3})),
            entry(25, json!({})),
            {"fileVersion":"bad"},
            7
        ]);
        let scanned = scan(index, &devices);
        // First match wins: the Acme lamp gets 23 (22 needs a reported hardware version).
        assert_eq!(scanned.found[0].as_ref().unwrap().0, 23);
        assert!(scanned.hardware[0]);
        // The plug's hardware version 3 is outside 22's range; 24 matches it.
        assert_eq!(scanned.found[1].as_ref().unwrap().0, 24);
        // The newer lamp matches 21 (minimum 11); an older listed version is not an update.
        assert_eq!(scanned.found[2].as_ref().unwrap().0, 21);
        let entry = scanned.found[0].as_ref().unwrap().1.as_ref().unwrap();
        assert_eq!(entry.digest, sha512(&"ab".repeat(64)));
        assert_eq!(entry.index_url, "https://example.org/index.json");
    }

    #[test]
    fn unverifiable_oversized_and_malformed_indexes_are_reported() {
        let devices = [device("lamp", "Acme", 10, None)];
        let scanned = scan(json!([entry(20, json!({"sha512":"00"}))]), &devices);
        assert_eq!(
            scanned.found[0].as_ref().unwrap().1,
            Err("image_unverifiable")
        );
        let unsized_entry = scan(json!([entry(20, json!({"fileSize":null}))]), &devices);
        assert_eq!(
            unsized_entry.found[0].as_ref().unwrap().1,
            Err("image_unverifiable")
        );
        let big = 40u64 * 1024 * 1024;
        let scanned = scan(json!([entry(20, json!({"fileSize": big}))]), &devices);
        assert_eq!(scanned.found[0].as_ref().unwrap().1, Err("image_too_large"));
        let plain = scan(
            json!([entry(20, json!({"url":"http://example.org/a.ota"}))]),
            &devices,
        );
        assert_eq!(
            plain.found[0].as_ref().unwrap().1,
            Err("insecure_image_url")
        );
        let notes = scan(
            json!([entry(
                20,
                json!({"releaseNotes":"https://example.org/notes"})
            )]),
            &devices,
        );
        assert_eq!(
            notes.found[0]
                .as_ref()
                .unwrap()
                .1
                .as_ref()
                .unwrap()
                .release_notes_url,
            Some("https://example.org/notes".into())
        );
        let text = scan(
            json!([entry(20, json!({"releaseNotes":"Fixes"}))]),
            &devices,
        );
        assert_eq!(
            text.found[0]
                .as_ref()
                .unwrap()
                .1
                .as_ref()
                .unwrap()
                .release_notes_url,
            None
        );
        for bad in [&b"{}"[..], &b"[{"[..], &b"[] []"[..], &b"\"x\""[..]] {
            let url = Url::parse("https://example.org/i.json").unwrap();
            let lookup = Lookup {
                devices: &devices,
                source: &url,
                named: false,
                policy: ota_sources::policy(url.as_str()),
                hosts: &[],
                entries: std::cell::Cell::new(0),
            };
            assert!(parse(bad, &lookup, Scanned::new(1)).is_err());
        }
    }

    #[test]
    fn allowed_hosts_restrict_where_images_come_from() {
        let devices = [device("lamp", "Acme", 10, None)];
        let list = json!([entry(20, json!({}))]);
        let hosts = vec!["fw.example.com".to_string()];
        let refused = lookup_scan(
            "https://example.org/index.json",
            list.clone(),
            &devices,
            &hosts,
            Scanned::new(1),
        )
        .unwrap();
        assert_eq!(
            refused.found[0].as_ref().unwrap().1,
            Err("image_host_not_allowed")
        );
        let hosts = vec!["example.org".to_string()];
        let allowed = lookup_scan(
            "https://example.org/index.json",
            list,
            &devices,
            &hosts,
            Scanned::new(1),
        )
        .unwrap();
        let entry = allowed.found[0].as_ref().unwrap().1.as_ref().unwrap();
        assert!(entry.validate(&hosts).is_ok());
        assert!(entry.validate(&["fw.example.com".into()]).is_err());
    }

    #[test]
    fn ikea_entries_offer_sha3_images_from_ikea_and_skip_excluded_types() {
        let mut lamp = device("KAJPLATS", "IKEA of Sweden", 16_777_216, None);
        lamp.identity.manufacturer_code = 0x117c;
        lamp.identity.image_type = 16_902;
        let mut bulb = lamp.clone();
        bulb.identity.image_type = 8710;
        let mut other = lamp.clone();
        other.identity.manufacturer_code = 0x1234;
        let image = |kind: u32, version: u32| {
            json!({"fw_image_type":kind,"fw_type":2,"fw_sha3_256":"13".repeat(32),
            "fw_binary_url":format!("https://fw.ota.homesmart.ikea.com/files/tradfri-cv-cct-unified_release_prod_v{version}_33e3.ota")})
        };
        let list = json!([
            {"fw_type":3,"fw_binary_url":"https://fw.ota.homesmart.ikea.com/files/DIRIGERA_release_prod_v2.975.3_a.raucb","size":281737251},
            image(16_902, 587_757_105),
            image(8710, 50_331_683),
            // Another manufacturer's device never takes an IKEA image.
            {"fw_image_type":16902,"fw_type":2,"fw_sha3_256":"14".repeat(32),"fw_binary_url":"https://example.org/x_v600000000_y.ota"}
        ]);
        let devices = [lamp, bulb, other];
        let scanned = lookup_scan(
            ota_sources::IKEA_INDEX,
            list,
            &devices,
            &[],
            Scanned::new(3),
        )
        .unwrap();
        let (version, entry) = scanned.found[0].as_ref().unwrap();
        assert_eq!(*version, 587_757_105);
        let entry = entry.as_ref().unwrap();
        assert_eq!(entry.digest, Digest::Sha3_256("13".repeat(32)));
        assert_eq!(entry.size, None);
        assert!(entry.validate(&[]).is_ok());
        assert_eq!(scanned.found[1].as_ref().unwrap().1, Err("image_excluded"));
        assert!(scanned.found[2].is_none());
        // An image the IKEA index names on another host is never offered.
        let elsewhere = json!([{"fw_image_type":16902,"fw_type":2,"fw_sha3_256":"13".repeat(32),
            "fw_binary_url":"https://example.org/files/a_v587757105_b.ota"}]);
        let scanned = lookup_scan(
            ota_sources::IKEA_INDEX,
            elsewhere,
            &devices[..1],
            &[],
            Scanned::new(1),
        )
        .unwrap();
        assert_eq!(
            scanned.found[0].as_ref().unwrap().1,
            Err("image_host_not_allowed")
        );
    }

    #[test]
    fn a_sonoff_image_takes_its_checksum_from_another_source_listing_the_same_image() {
        let mut sensor = device("SNZB-02P", "eWeLink", 0x2100, None);
        sensor.identity.manufacturer_code = 0x1286;
        sensor.identity.image_type = 2055;
        let devices = [sensor];
        let sonoff = json!([{"fw_binary_url":"https://zigbee-ota.sonoff.tech/releases/snzb-02p_v2.2.0.ota",
            "fw_file_version":8704,"fw_filesize":260018,"fw_image_type":2055,"fw_manufacturer_id":4742,"model_id":"SNZB-02P"}]);
        let first = lookup_scan(
            ota_sources::SONOFF_INDEX,
            sonoff.clone(),
            &devices,
            &[],
            Scanned::new(1),
        )
        .unwrap();
        assert!(first.found[0].is_none() && first.pending[0].is_some());
        // Without another source the image stays unverifiable.
        let report = decide(
            vec![Device {
                resource: Uuid::nil(),
                identity: Ok(devices[0].identity),
                model: "SNZB-02P".into(),
                manufacturer: "eWeLink".into(),
                ieee: None,
            }],
            first.clone(),
            vec![],
            true,
        );
        assert!(matches!(
            report.outcomes[0].finding,
            Finding::Unknown("image_unverifiable")
        ));
        // A community entry for another version or size does not supply the checksum.
        let community = |version: u32, size: u32| {
            json!([{"fileVersion":version,"fileSize":size,
            "url":"https://raw.githubusercontent.com/Koenkk/zigbee-OTA/master/images/Sonoff/snzb-02p_v2.2.0.ota",
            "sha512":"4A".repeat(64),"imageType":2055,"manufacturerCode":4742}])
        };
        let other = lookup_scan(
            DEFAULT_SOURCE,
            community(8704, 260_017),
            &devices,
            &[],
            first.clone(),
        )
        .unwrap();
        assert!(other.found[0].is_none());
        let completed = lookup_scan(
            DEFAULT_SOURCE,
            community(8704, 260_018),
            &devices,
            &[],
            first,
        )
        .unwrap();
        let (version, entry) = completed.found[0].as_ref().unwrap();
        let entry = entry.as_ref().unwrap();
        assert_eq!(*version, 8704);
        // The bytes come from SONOFF; the checksum from the community index.
        assert_eq!(
            entry.url,
            "https://zigbee-ota.sonoff.tech/releases/snzb-02p_v2.2.0.ota"
        );
        assert_eq!(entry.index_url, ota_sources::SONOFF_INDEX);
        assert_eq!(entry.digest_source.as_deref(), Some(DEFAULT_SOURCE));
        assert_eq!(entry.digest, sha512(&"4a".repeat(64)));
        assert_eq!(entry.size, Some(260_018));
        // A listed version that is not newer settles the device without a checksum.
        let mut current = devices[0].clone();
        current.identity.file_version = 8704;
        let settled = lookup_scan(
            ota_sources::SONOFF_INDEX,
            sonoff,
            &[current],
            &[],
            Scanned::new(1),
        )
        .unwrap();
        assert_eq!(settled.found[0].as_ref().unwrap().0, 8704);
    }

    /// An excerpt of Inovelli's `firmware-zha-v2.json` as published on 2026-10-14 (the
    /// VZM31-SN, VZM36 and VZM32-SN lists, including the mmWave module image).
    fn inovelli_list() -> Value {
        let image = |version: &str, kind: u32, url: &str| json!({"version":version,"channel":"beta","firmware":url,"manufacturer_id":4655,"image_type":kind});
        json!({
            "VZM31-SN":[
                image("00000011", 257, "https://files.inovelli.com/firmware/VZM31-SN/Beta/1.11/VZM31-SN_1.11.ota"),
                image("16908808", 257, "https://files.inovelli.com/firmware/VZM31-SN/Beta/2.08/VZM31-SN_2.08.ota"),
                image("16909060", 257, "https://files.inovelli.com/firmware/VZM31-SN/Production/3.04/VZM31-SN_3.04.ota"),
                image("16908818", 257, "https://github.com/InovelliUSA/Firmware/raw/3a73f98512f6e6f44fd5c89b7ee3402be5bbc4d1/Blue-Series/Zigbee/VZM31-SN-2-1-Switch/Beta/2.18/VZM31-SN_2.18-Beta.ota")
            ],
            "VZM36":[
                image("67174657", 1025, "https://github.com/InovelliUSA/Firmware/raw/6608d75c73b5200b20ed197653c9ad3af1f5c1e7/Blue-Series/Zigbee/VZM36-Fan-Plus-Light/Beta/1.01/VZM36_1.01-Beta.ota"),
                image("67174658", 1025, "https://inov.li/IRbxhx1646F/VZM36_1.02.ota")
            ],
            "VZM32-SN":[
                image("16973827", 259, "https://files.inovelli.com/firmware/VZM32-SN/Beta/0.03/VZM32-SN_0.03.ota"),
                image("100863491", 260, "https://inov.li/IRbxhx1646F/mmwave_module_fw_V3_14_3.ota"),
                image("16974082", 259, "https://files.inovelli.com/firmware/VZM32-SN/Production/1.02/VZM32-SN_1.02.ota")
            ],
            "":[image("1", 9, "https://inov.li/IRbxhx1646F/x.ota")]
        })
    }
    fn inovelli(model: &str, image_type: u16, version: u32) -> Matchable {
        let mut device = device(model, "Inovelli", version, None);
        device.identity.manufacturer_code = 0x122f;
        device.identity.image_type = image_type;
        device
    }
    /// The community index's entry for an Inovelli image: its own copy, size and SHA-512.
    fn community_inovelli(version: u32, kind: u32, size: Option<u64>, sha512: &str) -> Value {
        let mut entry = json!({"fileName":"VZM31-SN_3.04.ota","fileVersion":version,
            "url":"https://raw.githubusercontent.com/Koenkk/zigbee-OTA/master/images/Inovelli/VZM31-SN_3.04.ota",
            "imageType":kind,"manufacturerCode":4655,"sha512":sha512,"otaHeaderString":"EBL VM_SWITCH"});
        if let Some(size) = size {
            entry["fileSize"] = json!(size);
        }
        entry
    }

    #[test]
    fn an_inovelli_image_is_its_newest_listing_verified_by_another_sources_digest() {
        let devices = [
            // Runs 2.08; Inovelli lists 3.04 as its newest, after an older 2.18.
            inovelli("VZM31-SN", 257, 16_908_808),
            // Already runs the newest listed version, and one runs a version newer than listed.
            inovelli("VZM36", 1025, 67_174_658),
            inovelli("VZM36", 1025, 67_174_700),
            // The switch's own image type, not the mmWave module listed under the same model.
            inovelli("VZM32-SN", 259, 16_973_827),
            // A model Inovelli lists under another name is not listed for it.
            inovelli("VZM31-SN-X", 257, 16_908_808),
        ];
        let first = lookup_scan(
            ota_sources::INOVELLI_INDEX,
            inovelli_list(),
            &devices,
            &[],
            Scanned::new(devices.len()),
        )
        .unwrap();
        let pending = first.pending[0].as_ref().unwrap();
        assert_eq!((pending.file_version, pending.size), (16_909_060, None));
        assert_eq!(
            pending.url,
            "https://files.inovelli.com/firmware/VZM31-SN/Production/3.04/VZM31-SN_3.04.ota"
        );
        assert!(first.found[0].is_none());
        // Listed versions that are not newer settle their devices as current.
        assert_eq!(first.found[1].as_ref().unwrap().0, 67_174_658);
        assert_eq!(first.found[2].as_ref().unwrap().0, 67_174_658);
        assert_eq!(first.pending[3].as_ref().unwrap().file_version, 16_974_082);
        assert!(first.found[4].is_none() && first.pending[4].is_none());
        // Without another source the newest image cannot be verified.
        let identity = |m: &Matchable| Device {
            resource: Uuid::nil(),
            identity: Ok(m.identity),
            model: m.model.clone(),
            manufacturer: m.manufacturer.clone(),
            ieee: None,
        };
        let only = vec![Source {
            url: ota_sources::INOVELLI_INDEX.into(),
            failure: None,
            local: None,
        }];
        let report = decide(
            devices.iter().map(identity).collect(),
            first.clone(),
            only.clone(),
            true,
        );
        assert!(matches!(
            report.outcomes[0].finding,
            Finding::Unknown("image_unverifiable")
        ));
        assert!(matches!(report.outcomes[1].finding, Finding::Current));
        assert!(matches!(report.outcomes[2].finding, Finding::Current));
        assert!(matches!(
            report.outcomes[4].finding,
            Finding::Unknown("not_listed")
        ));
        // The community index lists 3.04 with its size and SHA-512: Inovelli's own bytes are
        // offered, bounded by that size and verified by that digest.
        let community = json!([
            community_inovelli(16_908_818, 257, Some(310_258), &"6D".repeat(64)),
            community_inovelli(16_909_060, 257, Some(319_866), &"0E".repeat(64)),
        ]);
        let completed =
            lookup_scan(DEFAULT_SOURCE, community, &devices, &[], first.clone()).unwrap();
        let (version, entry) = completed.found[0].as_ref().unwrap();
        let entry = entry.as_ref().unwrap();
        assert_eq!(*version, 16_909_060);
        assert_eq!(
            entry.url,
            "https://files.inovelli.com/firmware/VZM31-SN/Production/3.04/VZM31-SN_3.04.ota"
        );
        assert_eq!(entry.index_url, ota_sources::INOVELLI_INDEX);
        assert_eq!(entry.digest_source.as_deref(), Some(DEFAULT_SOURCE));
        assert_eq!(entry.digest, sha512(&"0e".repeat(64)));
        assert_eq!(entry.size, Some(319_866));
        assert!(entry.validate(&[]).is_ok());
        assert!(completed.pending[0].is_none());
        // The older 2.18 the community index lists does not stand in for the newest image.
        let older = json!([community_inovelli(
            16_908_818,
            257,
            Some(310_258),
            &"6D".repeat(64)
        )]);
        let other = lookup_scan(DEFAULT_SOURCE, older, &devices, &[], first.clone()).unwrap();
        assert!(other.found[0].is_none() && other.pending[0].is_some());
        // A digest without a size cannot bound the download; a malformed one is no digest.
        for (size, sha512) in [(None, "0E".repeat(64)), (Some(319_866), "0E".into())] {
            let list = json!([community_inovelli(16_909_060, 257, size, &sha512)]);
            let other = lookup_scan(DEFAULT_SOURCE, list, &devices, &[], first.clone()).unwrap();
            assert!(other.found[0].is_none(), "{size:?} {sha512}");
        }
        // A size above the image limit is never borrowed.
        let huge = json!([community_inovelli(
            16_909_060,
            257,
            Some(40 * 1024 * 1024),
            &"0E".repeat(64)
        )]);
        let other = lookup_scan(DEFAULT_SOURCE, huge, &devices, &[], first).unwrap();
        assert!(other.found[0].is_none());
    }

    #[test]
    fn inovelli_images_come_only_from_inovellis_locations_and_allowed_hosts() {
        let devices = [inovelli("VZM36", 1025, 67_174_400)];
        // The newest listing is a short link; with only the community host allowed it is
        // refused, although an older listing is on another server.
        let hosts = vec!["raw.githubusercontent.com".to_string()];
        let refused = lookup_scan(
            ota_sources::INOVELLI_INDEX,
            inovelli_list(),
            &devices,
            &hosts,
            Scanned::new(1),
        )
        .unwrap();
        assert_eq!(
            refused.found[0].as_ref().unwrap().1,
            Err("image_host_not_allowed")
        );
        assert!(refused.pending[0].is_none());
        // A listing elsewhere than Inovelli's locations is never fetched.
        let moved = json!({"VZM36":[{"version":"67174658","channel":"beta",
            "firmware":"https://example.org/VZM36_1.02.ota","manufacturer_id":4655,"image_type":1025}]});
        let refused = lookup_scan(
            ota_sources::INOVELLI_INDEX,
            moved,
            &devices,
            &[],
            Scanned::new(1),
        )
        .unwrap();
        assert_eq!(
            refused.found[0].as_ref().unwrap().1,
            Err("image_host_not_allowed")
        );
        // Another manufacturer's entries in the list are ignored.
        let foreign = json!({"VZM36":[{"version":"67174658","channel":"beta",
            "firmware":"https://inov.li/a.ota","manufacturer_id":4742,"image_type":1025}]});
        let mut other = devices[0].clone();
        other.identity.manufacturer_code = 4742;
        let ignored = lookup_scan(
            ota_sources::INOVELLI_INDEX,
            foreign,
            &[other],
            &[],
            Scanned::new(1),
        )
        .unwrap();
        assert!(ignored.found[0].is_none() && ignored.pending[0].is_none());
    }

    #[test]
    fn inovelli_lists_must_be_lists_by_model_within_the_entry_bound() {
        let devices = [inovelli("VZM36", 1025, 1)];
        let scan = |list: Value| {
            lookup_scan(
                ota_sources::INOVELLI_INDEX,
                list,
                &devices,
                &[],
                Scanned::new(1),
            )
        };
        assert!(scan(json!([])).is_err());
        assert!(scan(json!({"VZM36":{"version":"2"}})).is_err());
        assert!(scan(json!({"VZM36":[]})).is_ok());
        // The bound counts the entries of every model together.
        let full = vec![json!(0); ENTRIES];
        assert!(scan(json!({"a":full.clone()})).is_ok());
        assert!(scan(json!({"a":full,"b":[0]})).is_err());
    }

    #[test]
    fn ledvance_lists_are_read_from_their_firmwares_member() {
        let mut lamp = device("A19 RGBW", "LEDVANCE", 0x0010_0000, None);
        lamp.identity.manufacturer_code = 4489;
        lamp.identity.image_type = 25;
        let list = json!({"page":1,"firmwares":[{"blob":null,"identity":{"company":4489,"product":25,"version":{"major":0,"minor":16,"build":36,"revision":40}},
            "shA256":"ff".repeat(32),"productName":"A19 RGBW","fullName":"A19 RGBW/00102428/A19_RGBW.ota","length":180052}],"total":1});
        let scanned = lookup_scan(
            ota_sources::LEDVANCE_INDEX,
            list.clone(),
            &[lamp.clone()],
            &[],
            Scanned::new(1),
        )
        .unwrap();
        let entry = scanned.found[0].as_ref().unwrap().1.as_ref().unwrap();
        assert_eq!(entry.file_version, 0x0010_2428);
        assert_eq!(entry.size, Some(180_052));
        assert_eq!(entry.digest, Digest::Sha256("ff".repeat(32)));
        // Only the LEDVANCE source reads that shape; an array is its error.
        assert!(
            lookup_scan(
                ota_sources::LEDVANCE_INDEX,
                json!({"page":1}),
                &[lamp.clone()],
                &[],
                Scanned::new(1)
            )
            .is_err()
        );
        // Another URL reads a `firmwares` object as zigpy's format, where LEDVANCE's entries
        // describe no image, and an object without a list is an error.
        let elsewhere = lookup_scan(
            "https://example.org/index.json",
            list,
            &[lamp.clone()],
            &[],
            Scanned::new(1),
        )
        .unwrap();
        assert!(elsewhere.found[0].is_none() && elsewhere.best[0].is_none());
        assert!(
            lookup_scan(
                "https://example.org/index.json",
                json!({"page":1}),
                &[lamp],
                &[],
                Scanned::new(1)
            )
            .is_err()
        );
    }

    #[test]
    fn decisions_distinguish_current_available_and_unknown_with_plain_reasons() {
        let resource = Uuid::new_v4();
        let identity = Identity {
            manufacturer_code: 0x1234,
            image_type: 0x5678,
            file_version: 10,
            hardware_version: None,
        };
        let device = |identity: Result<Identity, &'static str>| Device {
            resource,
            identity,
            model: "lamp".into(),
            manufacturer: "Acme".into(),
            ieee: None,
        };
        let image = Entry {
            file_version: 20,
            size: Some(100),
            url: "https://example.org/a.ota".into(),
            digest: sha512(&"ab".repeat(64)),
            index_url: DEFAULT_SOURCE.into(),
            digest_source: None,
            release_notes_url: None,
        };
        let checked = || {
            vec![Source {
                url: DEFAULT_SOURCE.into(),
                failure: None,
                local: None,
            }]
        };
        let with = |found: Found, hardware: bool| Scanned {
            found: vec![found],
            hardware: vec![hardware],
            listed: vec![false],
            pending: vec![None],
            best: vec![None],
        };
        let report = decide(
            vec![device(Ok(identity))],
            with(Some((20, Ok(image.clone()))), false),
            checked(),
            true,
        );
        let result = device_result(&report);
        assert_eq!(result["status"], "update_available");
        assert_eq!(result["image"]["file_version"], 20);
        assert_eq!(result["image"]["digest"]["sha512"], "ab".repeat(64));
        assert_eq!(result["current"]["file_version"], 10);
        let report = decide(
            vec![device(Ok(identity))],
            with(Some((10, Ok(image.clone()))), false),
            checked(),
            true,
        );
        assert_eq!(device_result(&report)["status"], "up_to_date");
        let report = decide(
            vec![device(Ok(identity))],
            with(None, true),
            checked(),
            true,
        );
        assert_eq!(
            device_result(&report)["reason"]["code"],
            "hardware_version_unknown"
        );
        let report = decide(vec![device(Ok(identity))], with(None, false), vec![], true);
        assert_eq!(device_result(&report)["reason"]["code"], "no_source");
        let failed = vec![Source {
            url: DEFAULT_SOURCE.into(),
            failure: Some("source_unreachable"),
            local: None,
        }];
        let report = decide(vec![device(Ok(identity))], with(None, false), failed, true);
        let result = device_result(&report);
        assert_eq!(result["reason"]["code"], "source_unreachable");
        assert_eq!(result["sources"][0]["status"], "failed");
        // Network results keep only counts and the compact update list.
        let report = decide(
            vec![device(Ok(identity)), device(Err("ota_unsupported"))],
            with(Some((20, Ok(image))), false),
            checked(),
            false,
        );
        let result = network_result(&report);
        assert_eq!(result["checked"], 2);
        assert_eq!(result["update_available"], 1);
        assert_eq!(result["unknown_reasons"]["ota_unsupported"], 1);
        assert_eq!(
            result["updates"][0],
            json!({"resource_id":resource,"from":10,"to":20,"size":100})
        );
        assert!(matches!(
            report.outcomes[0].finding,
            Finding::Available { entry: None, .. }
        ));
        let vendor = sources_json(&[Source {
            url: ota_sources::IKEA_INDEX.into(),
            failure: None,
            local: None,
        }]);
        assert_eq!(vendor[0]["vendor"], "IKEA");
    }

    #[test]
    fn a_source_with_its_own_root_builds_a_client() {
        let root = ota_sources::policy(ota_sources::IKEA_INDEX).root;
        assert!(client(false, Duration::from_secs(1), root, vec![]).is_ok());
    }

    #[test]
    fn checked_entries_are_revalidated_before_download() {
        let mut image = Entry {
            file_version: 20,
            size: Some(100),
            url: "https://example.org/a.ota".into(),
            digest: sha512(&"ab".repeat(64)),
            index_url: DEFAULT_SOURCE.into(),
            digest_source: None,
            release_notes_url: None,
        };
        assert!(image.validate(&[]).is_ok());
        image.url = "http://example.org/a.ota".into();
        assert!(image.validate(&[]).is_err());
        image.url = "https://example.org/a.ota".into();
        image.digest = Digest::Sha512("AB".repeat(64));
        assert!(image.validate(&[]).is_err());
        image.digest = sha512(&"ab".repeat(64));
        image.size = Some(0);
        assert!(image.validate(&[]).is_err());
        // A stored result names its digest by algorithm.
        let stored = serde_json::to_value(&image).unwrap();
        assert!(stored["digest"]["sha512"].is_string() && stored.get("sha512").is_none());
        assert_eq!(identifier(&[1, 2, 0x1e, 0xf1, 0xee, 0x0b, 9]), Some(2));
        assert_eq!(identifier(&[0x1e, 0xf1, 0xee]), None);
        let mut hasher = image.digest.hasher();
        hasher.update(b"abc");
        assert_eq!(hasher.finish(), hex::encode(Sha512::digest(b"abc")));
    }

    const ZIGPY_IMAGES: &str =
        "https://raw.githubusercontent.com/zigpy/zigpy-ota/2026.10.1/images/";
    /// An entry of zigpy's index format for the test devices' identity.
    fn zigpy(version: u32, name: &str, extra: Value) -> Value {
        let mut value = json!({"binary_url":format!("{ZIGPY_IMAGES}{name}"),
            "manufacturer_id":0x1234,"image_type":0x5678,"file_version":version,"file_size":100,
            "checksum":format!("sha3-256:{}", "5a".repeat(32)),"release_notes":"- Fixes"});
        for (k, v) in extra.as_object().unwrap() {
            value[k] = v.clone();
        }
        value
    }
    /// Read a document as the index a source's release channel named.
    fn named_scan(
        source: &str,
        list: Value,
        devices: &[Matchable],
        scanned: Scanned,
    ) -> serde_json::Result<Parsed> {
        let bytes = serde_json::to_vec(&list).unwrap();
        let url = Url::parse(source).unwrap();
        let lookup = Lookup {
            devices,
            source: &url,
            named: true,
            policy: ota_sources::policy(source),
            hosts: &[],
            entries: std::cell::Cell::new(0),
        };
        parse(bytes.as_slice(), &lookup, scanned)
    }
    fn scanned(parsed: Parsed) -> Scanned {
        match parsed {
            Parsed::Scanned(scanned) => scanned,
            Parsed::Named(url, _) => panic!("unexpected release channel naming {url}"),
        }
    }

    #[test]
    fn zigpy_ota_lists_the_newest_matching_image_and_the_more_specific_of_equal_versions() {
        let devices = [
            device("lamp", "Acme", 10, None),
            device("plug", "Other", 10, Some(3)),
            device("lamp", "Acme", 30, None),
        ];
        let index = json!({"firmwares":[
            zigpy(20, "a-20.ota", json!({})),
            zigpy(25, "bulb-25.ota", json!({"model_names":["bulb","spot"]})),
            zigpy(24, "hw-24.ota", json!({"min_hardware_version":1,"max_hardware_version":2})),
            zigpy(22, "plain-22.ota", json!({})),
            zigpy(22, "acme-22.ota", json!({"manufacturer_names":["Acme"],"release_url":"https://github.com/zigpy/zigpy-ota/pull/7"})),
            zigpy(26, "old-only-26.ota", json!({"max_current_file_version":9})),
            {"file_version":"bad"},
            7
        ]});
        let found = scanned(
            named_scan(
                ota_sources::ZIGPY_OTA_INDEX,
                index,
                &devices,
                Scanned::new(3),
            )
            .unwrap(),
        );
        // Oldest first in the index; the newest matching version is the listing, and of two
        // equal versions the one restricted to the device's manufacturer.
        let (version, entry) = found.found[0].as_ref().unwrap();
        let entry = entry.as_ref().unwrap();
        assert_eq!(*version, 22);
        assert_eq!(entry.url, format!("{ZIGPY_IMAGES}acme-22.ota"));
        assert_eq!(entry.digest, Digest::Sha3_256("5a".repeat(32)));
        assert_eq!(entry.size, Some(100));
        // The configured release channel is the image's source, not the index it named.
        assert_eq!(entry.index_url, ota_sources::ZIGPY_OTA_INDEX);
        assert_eq!(
            entry.release_notes_url.as_deref(),
            Some("https://github.com/zigpy/zigpy-ota/pull/7")
        );
        assert!(entry.validate(&[]).is_ok());
        // A hardware range passed over for want of a reported hardware version is recorded.
        assert!(found.hardware[0]);
        // Another manufacturer's device takes the unrestricted entry of the same version.
        let plug = found.found[1].as_ref().unwrap().1.as_ref().unwrap();
        assert_eq!(plug.url, format!("{ZIGPY_IMAGES}plain-22.ota"));
        // A device already newer than every listing settles as current.
        let (newer, _) = found.found[2].as_ref().unwrap();
        assert_eq!(*newer, 22);
        let report = decide(
            devices
                .iter()
                .map(|m| Device {
                    resource: Uuid::nil(),
                    identity: Ok(m.identity),
                    model: m.model.clone(),
                    manufacturer: m.manufacturer.clone(),
                    ieee: None,
                })
                .collect(),
            found,
            vec![Source {
                url: ota_sources::ZIGPY_OTA_INDEX.into(),
                failure: None,
                local: None,
            }],
            true,
        );
        assert!(matches!(
            report.outcomes[0].finding,
            Finding::Available {
                file_version: 22,
                ..
            }
        ));
        assert!(matches!(report.outcomes[2].finding, Finding::Current));
    }

    #[test]
    fn zigpy_ota_images_stay_in_its_repository_and_need_their_size_and_digest() {
        let devices = [device("lamp", "Acme", 10, None)];
        let one = |entry: Value| {
            let parsed = named_scan(
                ota_sources::ZIGPY_OTA_INDEX,
                json!({"firmwares":[entry]}),
                &devices,
                Scanned::new(1),
            )
            .unwrap();
            scanned(parsed).found[0].as_ref().unwrap().1.clone()
        };
        assert_eq!(
            one(zigpy(
                20,
                "x.ota",
                json!({"binary_url":"https://example.org/x.ota"})
            )),
            Err("image_host_not_allowed")
        );
        let mut unsized_entry = zigpy(20, "x.ota", json!({}));
        unsized_entry.as_object_mut().unwrap().remove("file_size");
        assert_eq!(one(unsized_entry), Err("image_unverifiable"));
        assert_eq!(
            one(zigpy(20, "x.ota", json!({"checksum":"sha3-256:00"}))),
            Err("image_unverifiable")
        );
        assert_eq!(
            one(zigpy(20, "x.ota", json!({"file_size":40u64 * 1024 * 1024}))),
            Err("image_too_large")
        );
        // Another URL in zigpy's format takes images from any HTTPS server.
        let general = named_scan(
            "https://example.org/version.json",
            json!({"firmwares":[zigpy(20, "x.ota", json!({"binary_url":"https://example.org/x.ota"}))]}),
            &devices,
            Scanned::new(1),
        )
        .unwrap();
        let entry = scanned(general).found[0].clone().unwrap().1.unwrap();
        assert_eq!(entry.url, "https://example.org/x.ota");
        // At another URL zigpy's index is read without a release channel too.
        let direct = lookup_scan(
            "https://example.org/zigpy.json",
            json!({"firmwares":[zigpy(20, "x.ota", json!({}))]}),
            &devices,
            &[],
            Scanned::new(1),
        )
        .unwrap();
        assert_eq!(direct.found[0].as_ref().unwrap().0, 20);
    }

    #[test]
    fn release_channel_files_name_the_index_to_read_and_nothing_else() {
        let devices = [device("lamp", "Acme", 10, None)];
        let channel = json!({"schemas":{
            "zigpy_v1":{"version":"2026.1.1","url":"https://github.com/zigpy/zigpy-ota/releases/download/2026.1.1/zigpy_v1_ota.json"},
            "z2m_v1":{"version":"2026.10.1","url":"https://github.com/zigpy/zigpy-ota/releases/download/2026.10.1/z2m_v1_ota.json"},
            "zigpy_v2":{"version":"2026.10.1","url":"https://github.com/zigpy/zigpy-ota/releases/download/2026.10.1/zigpy_v2_ota.json"}}});
        let read = |source: &str, document: &Value| {
            let bytes = serde_json::to_vec(document).unwrap();
            let url = Url::parse(source).unwrap();
            let lookup = Lookup {
                devices: &devices,
                source: &url,
                named: false,
                policy: ota_sources::policy(source),
                hosts: &[],
                entries: std::cell::Cell::new(0),
            };
            parse(bytes.as_slice(), &lookup, Scanned::new(1))
        };
        let Parsed::Named(index, _) = read(ota_sources::ZIGPY_OTA_INDEX, &channel).unwrap() else {
            panic!("a release channel names its index");
        };
        assert_eq!(
            index,
            "https://github.com/zigpy/zigpy-ota/releases/download/2026.10.1/zigpy_v2_ota.json"
        );
        // A channel file at another URL is read the same way.
        assert!(matches!(
            read("https://example.org/stable.json", &channel).unwrap(),
            Parsed::Named(..)
        ));
        // zigpy-ota's channel must be a channel file naming a zigpy v2 index.
        for wrong in [
            json!([]),
            json!({"firmwares":[]}),
            json!({"schemas":{"z2m_v1":{"url":"https://github.com/zigpy/zigpy-ota/releases/download/x/z2m.json"}}}),
            json!({"schemas":{"zigpy_v2":{"version":"1"}}}),
        ] {
            assert!(
                read(ota_sources::ZIGPY_OTA_INDEX, &wrong).is_err(),
                "{wrong}"
            );
        }
        // The named index is zigpy's format: never an array or another channel file.
        for wrong in [json!([zigpy(20, "x.ota", json!({}))]), channel.clone()] {
            assert!(
                named_scan(
                    ota_sources::ZIGPY_OTA_INDEX,
                    wrong.clone(),
                    &devices,
                    Scanned::new(1)
                )
                .is_err(),
                "{wrong}"
            );
        }
        // The named index stays in zigpy-ota's release location, over HTTPS; a loopback
        // channel may name a loopback index.
        let zigpy_ota = Url::parse(ota_sources::ZIGPY_OTA_INDEX).unwrap();
        let policy = ota_sources::policy(ota_sources::ZIGPY_OTA_INDEX);
        assert!(named_index(&index, &zigpy_ota, &policy).is_some());
        for elsewhere in [
            "https://example.org/zigpy_v2_ota.json",
            "http://github.com/zigpy/zigpy-ota/releases/download/2026.10.1/zigpy_v2_ota.json",
            "https://github.com/someone/zigpy-ota/releases/download/x.json",
        ] {
            assert!(
                named_index(elsewhere, &zigpy_ota, &policy).is_none(),
                "{elsewhere}"
            );
        }
        let local = Url::parse("http://127.0.0.1:9/stable.json").unwrap();
        let general = ota_sources::policy(local.as_str());
        assert!(named_index("http://127.0.0.1:9/index.json", &local, &general).is_some());
        assert!(named_index("http://example.org/index.json", &local, &general).is_none());
        assert!(named_index("http://127.0.0.1:9/index.json", &zigpy_ota, &policy).is_none());
    }

    #[test]
    fn a_zigpy_ota_image_without_a_checksum_borrows_a_later_sources_digest() {
        let mut sensor = device("S60ZBTPF", "SONOFF", 0x2002, None);
        sensor.identity.manufacturer_code = 0x1286;
        sensor.identity.image_type = 11;
        let devices = [sensor];
        let mut listed = zigpy(
            0x2103,
            "1286-000B-00002103.ota",
            json!({"manufacturer_id":0x1286,"image_type":11,"file_size":250_000}),
        );
        listed.as_object_mut().unwrap().remove("checksum");
        let first = scanned(
            named_scan(
                ota_sources::ZIGPY_OTA_INDEX,
                json!({"firmwares":[zigpy(0x2003, "old.ota", json!({"manufacturer_id":0x1286,"image_type":11})), listed]}),
                &devices,
                Scanned::new(1),
            )
            .unwrap(),
        );
        assert!(first.found[0].is_none());
        let pending = first.pending[0].as_ref().unwrap();
        assert_eq!(
            (pending.file_version, pending.size),
            (0x2103, Some(250_000))
        );
        let community = json!([{"fileVersion":0x2103,"fileSize":250_000,"url":"https://example.org/s.ota",
            "sha512":"4A".repeat(64),"imageType":11,"manufacturerCode":0x1286}]);
        let completed = lookup_scan(DEFAULT_SOURCE, community, &devices, &[], first).unwrap();
        let entry = completed.found[0].as_ref().unwrap().1.as_ref().unwrap();
        assert_eq!(entry.url, format!("{ZIGPY_IMAGES}1286-000B-00002103.ota"));
        assert_eq!(entry.index_url, ota_sources::ZIGPY_OTA_INDEX);
        assert_eq!(entry.digest_source.as_deref(), Some(DEFAULT_SOURCE));
        assert_eq!(entry.digest, sha512(&"4a".repeat(64)));
    }

    /// An OTA file with optional hardware range and destination, one upgrade element.
    fn ota_file(version: u32, hardware: Option<(u16, u16)>, destination: Option<u64>) -> Vec<u8> {
        let control = u16::from(destination.is_some()) << 1 | u16::from(hardware.is_some()) << 2;
        let length =
            56 + if destination.is_some() { 8 } else { 0 } + if hardware.is_some() { 4 } else { 0 };
        let payload = [9u8; 30];
        let mut out = 0x0BEE_F11Eu32.to_le_bytes().to_vec();
        out.extend(0x0100u16.to_le_bytes());
        out.extend((length as u16).to_le_bytes());
        out.extend(control.to_le_bytes());
        out.extend(0x1234u16.to_le_bytes());
        out.extend(0x5678u16.to_le_bytes());
        out.extend(version.to_le_bytes());
        out.extend(2u16.to_le_bytes());
        out.extend([0u8; 32]);
        out.extend((length as u32 + 6 + payload.len() as u32).to_le_bytes());
        if let Some(ieee) = destination {
            out.extend(ieee.to_le_bytes());
        }
        if let Some((min, max)) = hardware {
            out.extend(min.to_le_bytes());
            out.extend(max.to_le_bytes());
        }
        out.extend(0u16.to_le_bytes());
        out.extend((payload.len() as u32).to_le_bytes());
        out.extend(payload);
        out
    }

    #[tokio::test]
    async fn local_directories_offer_their_newest_matching_image_by_its_own_header() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap().to_owned();
        std::fs::write(dir.path().join("a-5.ota"), ota_file(5, None, None)).unwrap();
        std::fs::write(
            dir.path().join("b-6-hw.ota"),
            ota_file(6, Some((1, 2)), None),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("c-7-one.ota"),
            ota_file(7, None, Some(0x0012_4b00_0102_0304)),
        )
        .unwrap();
        std::fs::write(dir.path().join("d-5-copy.ota"), ota_file(5, None, None)).unwrap();
        std::fs::write(dir.path().join("readme.txt"), b"place images here").unwrap();
        let device = |version: u32, hardware: Option<u16>, ieee: Option<&str>| Device {
            resource: Uuid::new_v4(),
            identity: Ok(Identity {
                manufacturer_code: 0x1234,
                image_type: 0x5678,
                file_version: version,
                hardware_version: hardware,
            }),
            model: "lamp".into(),
            manufacturer: "Acme".into(),
            ieee: ieee.map(String::from),
        };
        let devices = vec![
            // Hardware unknown: the hardware-ranged 6 is passed over, 5 is offered.
            device(4, None, None),
            // Hardware 1 takes 6.
            device(4, Some(1), None),
            // Newer than every image here, and no index source: up to date.
            device(9, None, None),
            // The image addressed to this device by its header.
            device(4, None, Some("0x00124B0001020304")),
        ];
        let settings = Settings {
            index_sources: vec![],
            image_hosts: vec![],
            local_directories: vec![path.clone()],
        };
        assert!(settings.enabled() && settings.validate().is_ok());
        let deadline = Instant::now() + Duration::from_secs(30);
        let report = check(settings.clone(), devices.clone(), true, deadline).await;
        let versions: Vec<Option<u32>> = report
            .outcomes
            .iter()
            .map(|o| match &o.finding {
                Finding::Available { file_version, .. } => Some(*file_version),
                _ => None,
            })
            .collect();
        assert_eq!(versions, [Some(5), Some(6), None, Some(7)]);
        assert!(matches!(report.outcomes[2].finding, Finding::Current));
        let Finding::Available {
            entry: Some(entry), ..
        } = &report.outcomes[0].finding
        else {
            panic!("an available local image");
        };
        let file = std::fs::read(dir.path().join("a-5.ota")).unwrap();
        assert_eq!(
            entry.digest,
            Digest::Sha256(hex::encode(Sha256::digest(&file)))
        );
        assert_eq!(entry.size, Some(file.len() as u64));
        assert!(entry.url.starts_with("file:///") && entry.url.ends_with("/a-5.ota"));
        assert_eq!(entry.index_url, ota_local::url(&path).unwrap().as_str());
        assert!(settings.configured(&entry.index_url));
        assert!(!Settings::default().configured(&entry.index_url));
        // The allowed image hosts do not apply to the gateway's own files.
        assert_eq!(
            entry.validate(&["fw.example.com".into()]).unwrap().scheme(),
            "file"
        );
        // A single-device result names the directory; the sources say what it held.
        let one = Report {
            outcomes: vec![report.outcomes[0].clone()],
            sources: report.sources.clone(),
        };
        let result = device_result(&one);
        assert_eq!(result["image"]["directory"], json!(path));
        assert_eq!(
            result["image"]["digest"]["sha256"],
            json!(hex::encode(Sha256::digest(&file)))
        );
        assert_eq!(result["sources"][0]["directory"], json!(path));
        assert_eq!(result["sources"][0]["status"], "checked");
        assert_eq!(result["sources"][0]["images"], 3);
        assert_eq!(
            result["sources"][0]["ignored"],
            json!({"malformed":1,"duplicate":1})
        );
        // A network check needs no digest beyond the offered images' and lists the updates.
        let network =
            network_result(&check(settings.clone(), devices.clone(), false, deadline).await);
        assert_eq!(
            (
                network["update_available"].as_u64(),
                network["up_to_date"].as_u64()
            ),
            (Some(3), Some(1))
        );
        // A local image that is not newer leaves the device to the index sources: a failing
        // source is reported, not hidden behind the local listing.
        let mut with_index = settings.clone();
        with_index.index_sources = vec!["http://127.0.0.1:9/index.json".into()];
        let report = check(with_index, vec![devices[2].clone()], true, deadline).await;
        assert!(matches!(
            report.outcomes[0].finding,
            Finding::Unknown("source_unreachable")
        ));
    }

    #[tokio::test]
    async fn a_missing_or_crowded_directory_is_a_typed_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let device = Device {
            resource: Uuid::nil(),
            identity: Ok(Identity {
                manufacturer_code: 0x1234,
                image_type: 0x5678,
                file_version: 1,
                hardware_version: None,
            }),
            model: "lamp".into(),
            manufacturer: "Acme".into(),
            ieee: None,
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        let missing = dir.path().join("absent").to_str().unwrap().to_owned();
        let settings = |directory: &str| Settings {
            index_sources: vec![],
            image_hosts: vec![],
            local_directories: vec![directory.to_owned()],
        };
        let report = check(settings(&missing), vec![device.clone()], true, deadline).await;
        assert!(matches!(
            report.outcomes[0].finding,
            Finding::Unknown("directory_missing")
        ));
        let result = device_result(&report);
        assert_eq!(result["sources"][0]["status"], "failed");
        assert_eq!(result["sources"][0]["reason"]["code"], "directory_missing");
        assert_eq!(result["sources"][0]["directory"], json!(missing));
        assert!(result["sources"][0].get("images").is_none());
        for i in 0..=ota_local::ENTRIES {
            std::fs::write(
                dir.path().join(format!("{i:03}.ota")),
                ota_file(2, None, None),
            )
            .unwrap();
        }
        let crowded = dir.path().to_str().unwrap().to_owned();
        let report = check(settings(&crowded), vec![device], true, deadline).await;
        assert!(matches!(
            report.outcomes[0].finding,
            Finding::Unknown("directory_too_large")
        ));
    }

    #[test]
    fn local_directory_settings_are_bounded_and_checked_images_stay_in_them() {
        #[cfg(unix)]
        let (a, b) = ("/srv/ota", "/srv/ota2");
        #[cfg(windows)]
        let (a, b) = ("C:\\ota", "C:\\ota2");
        let with = |directories: &[&str]| Settings {
            index_sources: vec![],
            image_hosts: vec![],
            local_directories: directories.iter().map(|d| d.to_string()).collect(),
        };
        assert!(with(&[a, b]).validate().is_ok());
        assert!(with(&[a, a]).validate().is_err());
        assert!(with(&[a; 5]).validate().is_err());
        assert!(with(&["relative/ota"]).validate().is_err());
        assert!(!with(&[]).enabled());
        // A checked local image is a file directly in its directory, with a size and SHA-256.
        let index = ota_local::url(a).unwrap().to_string();
        let mut entry = Entry {
            file_version: 5,
            size: Some(100),
            url: format!("{index}a.ota"),
            digest: Digest::Sha256("ab".repeat(32)),
            index_url: index.clone(),
            digest_source: None,
            release_notes_url: None,
        };
        assert!(entry.validate(&[]).is_ok());
        entry.url = format!("{index}sub/a.ota");
        assert!(entry.validate(&[]).is_err());
        entry.url = format!("{index}a.ota");
        entry.digest = sha512(&"ab".repeat(64));
        assert!(entry.validate(&[]).is_err());
        entry.digest = Digest::Sha256("ab".repeat(32));
        entry.size = None;
        assert!(entry.validate(&[]).is_err());
    }
}
