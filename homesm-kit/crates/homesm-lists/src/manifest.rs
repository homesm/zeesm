//! The manifest of a marketplace item (`contracts/schemas/manifest.schema.json`,
//! docs/contracts/marketplace.md), as the catalogue carries it.
//!
//! A catalogue may come from a newer HomeSM than the program that reads it, so nothing here
//! refuses a field or a word it does not know: an unknown field is passed over, an unknown
//! kind of item, level or way to run is kept as `Unknown` or `Other` for the caller to skip.

use serde::{Deserialize, Serialize};

use crate::version::{Range, Version};

/// What an item is, who published it, what it needs and what it asks for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    /// The manifest's format number: 1.
    pub format: u32,
    /// `<publisher>.<name>`, unique in the catalogue.
    pub id: String,
    /// The name the install screen shows.
    pub name: String,
    /// One or two sentences about it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// This version.
    pub version: Version,
    /// What kind of item it is.
    pub item: ItemKind,
    /// Who published it.
    pub publisher: Publisher,
    /// An SPDX licence expression.
    pub licence: String,
    /// Where its source is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// The versions of HomeSM it works with.
    pub homesm: Range,
    /// The languages its texts are in.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
    /// Every file of the item with its SHA-256.
    pub files: Vec<ManifestFile>,
    /// For a module: how it runs and what it asks for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<Module>,
    /// For a card: its entry file and what it reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<Card>,
    /// The abandoned item this one takes over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
}

/// The kinds of item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    /// A program that adds a kind of device or a service.
    Module,
    /// One or more device descriptions.
    DeviceDescriptions,
    /// A rule with blanks.
    Recipe,
    /// A theme, an icon set or a language.
    Look,
    /// A tile or view for the screens.
    Card,
    /// A page of the home screen, with blanks.
    Page,
    /// A kind this version of HomeSM does not know.
    #[serde(other)]
    Unknown,
}

/// Who published an item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Publisher {
    /// The publisher's id, the first half of the item's.
    pub id: String,
    /// The publisher's name.
    pub name: String,
    /// The publisher's web page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Where to ask for help.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub support: Option<String>,
}

/// One file of an item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestFile {
    /// Its path inside the item.
    pub path: String,
    /// Its SHA-256 in lower-case hexadecimal.
    pub sha256: String,
    /// For a program file: the machine it is built for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

/// What a module declares.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Module {
    /// The versions of the module protocol it speaks.
    pub protocol: Vec<u32>,
    /// How it runs.
    pub runs: Runs,
    /// The most memory it takes, in MiB: the cap it is started with.
    pub memory_mib: f64,
    /// The most its data folder may hold, in MiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_mib: Option<f64>,
    /// Whether it fits on a lone SMHUB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_on_smhub: Option<bool>,
    /// The capabilities its devices can have.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub offers: Vec<String>,
    /// The set-up flows it offers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub setup: Vec<String>,
}

/// How a module runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Runs {
    /// Built into HomeSM's executable, started in a role.
    Role {
        /// The role's name.
        role: String,
    },
    /// A program of its own, one file per machine.
    Program {
        /// The program's path inside the item, without the machine's suffix.
        program: String,
    },
    /// A way to run this version of HomeSM does not know.
    Other(serde_json::Value),
}

/// What a card declares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Card {
    /// Its entry file.
    pub entry: String,
    /// The version of the card interface it is written for.
    pub card_interface: u32,
    /// The capabilities whose values it shows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reads: Vec<String>,
    /// Whether it sends commands to the devices it is given.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub controls: bool,
}

/// `<publisher>.<name>`. The publisher's half is 1 to 39 lower-case letters, digits, hyphens
/// and underscores, beginning with a letter or a digit: a GitHub login in lower case fits.
/// The name's half is 1 to 64 lower-case letters, digits and underscores, beginning with a
/// letter.
#[must_use]
pub fn is_item_id(id: &str) -> bool {
    let Some((publisher, name)) = id.split_once('.') else {
        return false;
    };
    let lower = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    (1..=39).contains(&publisher.len())
        && publisher.bytes().next().is_some_and(lower)
        && publisher.bytes().all(|b| lower(b) || b == b'-' || b == b'_')
        && (1..=64).contains(&name.len())
        && name.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && name.bytes().all(|b| lower(b) || b == b'_')
}
