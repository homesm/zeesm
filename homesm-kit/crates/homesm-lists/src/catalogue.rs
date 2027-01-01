//! The marketplace catalogue: every item a home can install, who made it, its versions and
//! their files, and the versions that were withdrawn (docs/contracts/marketplace.md, "The
//! catalogue").
//!
//! It is one plain JSON file, which lists the data items and the apps. A home takes it from the
//! address it was fetched from and holds it to its limits, to its own time and to what its
//! labels may say, and an app's file to the repository the catalogue names for it
//! ([`Item::files_are_its_releases`]). What protects the home beside that: only an
//! administrator installs an item, and the home checks every file whatever a catalogue says.

use std::collections::HashSet;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::channel::{Digest, check_download, lies_below, same_file};
use crate::manifest::{Manifest, is_item_id};
use crate::version::{Range, Version};

/// The largest the catalogue may be: 4 MiB. A caller reads no more than this.
pub const CATALOGUE_MAX_BYTES: usize = 4 * 1024 * 1024;
/// The most items a catalogue lists.
pub const CATALOGUE_ITEMS_MAX: usize = 2000;
/// The most versions an item lists.
pub const ITEM_VERSIONS_MAX: usize = 20;
/// The most withdrawn versions a catalogue lists.
pub const WITHDRAWN_MAX: usize = 2000;
/// The most blocked items and repositories a catalogue lists.
pub const BLOCKED_MAX: usize = 2000;
/// The largest an item's file may be: 256 MiB.
pub const ITEM_FILE_MAX_BYTES: u64 = 256 * 1024 * 1024;
/// How far ahead of the reader's clock a catalogue's `issued` may be: a day. Nothing
/// proves when a catalogue was made, so a home compares the time only with its own clock,
/// never with the catalogue it holds.
pub const ISSUED_AHEAD_MAX_SECONDS: u64 = 86_400;
/// The longest name a label shows, in characters.
pub const AUTHOR_NAME_MAX: usize = 40;
/// The most entries of `tested_with`, and the longest one, in characters.
pub const TESTED_WITH_MAX: usize = 8;
pub const TESTED_WITH_LEN_MAX: usize = 100;
/// The longest a withdrawal's reason may be, in bytes.
const REASON_MAX_LEN: usize = 800;

/// The words that the name in a community item's label never holds, written in lower case
/// and compared with the name in lower case without its spaces, dots, hyphens and
/// underscores: a label must not read as the project's own or as a promise of testing.
/// Before the comparison a letter that reads as another is taken as that other, in the word
/// and in the name: `l`, `I`, `1` and `|` as one letter, `0` as `o`, and `rn` as `m`.
pub const RESERVED_WORDS: [&str; 5] = ["official", "homesm", "verified", "tested", "certified"];
/// Those of them that are names of the project: in a text of several words
/// ([`reads_as_reserved`]) they are found inside a longer word too.
const JOINED_WORDS: [&str; 1] = ["homesm"];

/// Why a catalogue was refused. [`Refused::code`] is stable: an interface shows its own text
/// for it, in the person's language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// The file is longer than a catalogue may be.
    TooLarge {
        /// The most bytes a catalogue may have.
        limit: usize,
    },
    /// The file is not JSON, or not an object.
    Malformed(String),
    /// The document is of another kind than a catalogue.
    Kind {
        /// The kind the document names.
        found: String,
    },
    /// The catalogue says it was made more than a day after the reader's time.
    Ahead {
        /// The catalogue's `issued`, in seconds since 1970-01-01 UTC.
        issued: u64,
    },
    /// The document is not a catalogue within its limits.
    Document(String),
}

impl Refused {
    /// A stable word for the case: `too_large`, `malformed`, `kind`, `ahead`, `document`.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Refused::TooLarge { .. } => "too_large",
            Refused::Malformed(_) => "malformed",
            Refused::Kind { .. } => "kind",
            Refused::Ahead { .. } => "ahead",
            Refused::Document(_) => "document",
        }
    }
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refused::TooLarge { limit } => write!(f, "the catalogue is larger than {limit} bytes"),
            Refused::Malformed(why) => write!(f, "the file is not a catalogue: {why}"),
            Refused::Kind { found } => write!(f, "the file is a {found} document, not a catalogue"),
            Refused::Ahead { issued } => write!(
                f,
                "the catalogue says it was made at {issued} seconds since 1970, more than a day ahead of this \
                 machine's clock"
            ),
            Refused::Document(why) => write!(f, "the catalogue is not valid: {why}"),
        }
    }
}

impl std::error::Error for Refused {}

/// The catalogue document (`contracts/schemas/catalogue.schema.json`). Times are seconds
/// since 1970-01-01 UTC.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename = "catalogue")]
pub struct Catalogue {
    /// When the catalogue was made.
    pub issued: u64,
    /// The items, each id once.
    pub items: Vec<Item>,
    /// Versions that must not be installed.
    pub withdrawn: Vec<Withdrawn>,
    /// Whole items and whole repositories of which no version may be installed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked: Vec<Blocked>,
}

/// One item of the catalogue.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    /// Who made it: the project, or someone else. It comes from the catalogue, never from the
    /// item.
    pub level: Level,
    /// Who made it, by name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<Author>,
    /// For an app: the author's repository its versions' files come from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<Repository>,
    /// For an official item: what it was tried on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tested_with: Vec<String>,
    /// The manifest of its newest version.
    pub manifest: Manifest,
    /// The versions that can be installed, the newest first; the first is the manifest's.
    pub versions: Vec<ItemVersion>,
}

/// Who made an item (docs/contracts/marketplace.md, "Labels and trust").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    /// The project's own.
    Official,
    /// Everyone else's.
    Community,
    /// A level this version of HomeSM does not know: its items are passed over.
    #[serde(other)]
    Unknown,
}

/// Who made an item, as the catalogue names them: for a community item the GitHub account
/// whose pull request brought it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Author {
    /// The name the label shows.
    pub name: String,
    /// The GitHub login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<String>,
    /// The GitHub account's permanent number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u64>,
}

/// One version of an item and its file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemVersion {
    /// The version.
    pub version: Version,
    /// The versions of HomeSM it works with.
    pub homesm: Range,
    /// Where its file is fetched from, an `https` address.
    pub url: String,
    /// The file's SHA-256 in lower-case hexadecimal.
    pub sha256: String,
    /// The file's length in bytes.
    pub size: u64,
}

impl ItemVersion {
    /// Whether a downloaded file is this version's: the same SHA-256 and the same length.
    #[must_use]
    pub fn is(&self, sha256: &[u8; 32], size: u64) -> bool {
        same_file(&self.sha256, self.size, sha256, size)
    }
}

/// A version that was withdrawn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Withdrawn {
    /// The item's id.
    pub id: String,
    /// The version.
    pub version: Version,
    /// Why, in English, in a sentence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// An item or a repository that is blocked, now and later.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blocked {
    /// The item's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The repository, `<owner>/<name>` in lower case: its app is blocked from a link too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// Why, in English, in a sentence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// An app's repository on GitHub, with the numbers that stay when it or its owner is renamed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repository {
    /// `<owner>/<name>` in lower case.
    pub name: String,
    /// The repository's permanent number.
    pub id: u64,
    /// Its owner's permanent number.
    pub owner: u64,
}

/// Whether `name` has the shape of a repository's name in lower case: `<owner>/<name>`, the
/// owner a GitHub login, the name 1 to 100 letters, digits, dots, hyphens and underscores,
/// and not dots alone.
#[must_use]
pub fn is_repository(name: &str) -> bool {
    let Some((owner, name)) = name.split_once('/') else {
        return false;
    };
    let lower = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    is_login(owner)
        && owner.bytes().all(|b| lower(b) || b == b'-')
        && (1..=100).contains(&name.len())
        && name.bytes().all(|b| lower(b) || matches!(b, b'.' | b'-' | b'_'))
        && name.bytes().any(|b| b != b'.')
}

/// Whether `login` has the shape of a GitHub login: letters, digits and single hyphens
/// inside, 1 to 39 characters.
#[must_use]
pub fn is_login(login: &str) -> bool {
    let bytes = login.as_bytes();
    (1..=39).contains(&bytes.len())
        && bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        && !login.starts_with('-')
        && !login.ends_with('-')
        && !login.contains("--")
}

/// Whether a label may show `name`: 1 to [`AUTHOR_NAME_MAX`] characters, each a letter or
/// digit of ASCII, a space, a dot, a hyphen or an underscore, the first a letter or digit,
/// and none of the [`RESERVED_WORDS`] in it. A letter of another alphabet can look like one
/// of ours, and a control or direction character can reorder what is read: none passes.
#[must_use]
pub fn is_label_name(name: &str) -> bool {
    let shaped = (1..=AUTHOR_NAME_MAX).contains(&name.len())
        && name.bytes().next().is_some_and(|b| b.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'.' | b'-' | b'_'));
    if !shaped {
        return false;
    }
    !holds_reserved_anywhere(name)
}

/// Whether one of the [`RESERVED_WORDS`] stands anywhere in a text of one word, such as a
/// login or a label's name, with its spaces, dots, hyphens and underscores taken out.
pub(crate) fn holds_reserved_anywhere(text: &str) -> bool {
    let plain = folded(text.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '|'));
    RESERVED_WORDS
        .iter()
        .any(|word| holds(&plain, &folded(word.chars())))
}

/// One letter of a folded text: a letter or digit of ASCII, or a Latin letter with a mark,
/// which stands for whichever plain letter it is read as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Letter {
    Plain(char),
    Marked,
}

/// Letters in lower case with every one that reads as another taken as that other: `l`,
/// `i`, `1` and `|` as one letter, `0` as `o`, and `rn` as `m`.
fn folded(text: impl Iterator<Item = char>) -> Vec<Letter> {
    let mut out: Vec<Letter> = Vec::new();
    for c in text {
        let letter = match c.to_ascii_lowercase() {
            'i' | 'l' | '1' | '|' => Letter::Plain('l'),
            '0' => Letter::Plain('o'),
            c if c.is_ascii_alphanumeric() => Letter::Plain(c),
            _ => Letter::Marked,
        };
        if letter == Letter::Plain('n') && out.last() == Some(&Letter::Plain('r')) {
            out.pop();
            out.push(Letter::Plain('m'));
        } else {
            out.push(letter);
        }
    }
    out
}

fn same(a: &[Letter], b: &[Letter]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x == y || *x == Letter::Marked || *y == Letter::Marked)
}

fn holds(text: &[Letter], word: &[Letter]) -> bool {
    !word.is_empty() && text.windows(word.len()).any(|window| same(window, word))
}

/// A Latin letter with a mark, as a text of several words may hold one (U+00C0 to U+024F):
/// not the signs among them, and not the letters that pass for a plain one without any mark
/// (the dotless i, the barred l, the kra).
pub(crate) fn is_marked_latin(c: char) -> bool {
    matches!(u32::from(c), 0x00C0..=0x024F)
        && !matches!(u32::from(c), 0x00D7 | 0x00F7 | 0x0131 | 0x0138 | 0x0141 | 0x0142)
}

/// Whether a text of several words that a home shows with no label beside it, such as the
/// maker and model of a community item's description in "Add a device", reads as the
/// project's own or as a promise of testing, or cannot be judged. It does when
///
/// - it holds a character that is neither printable ASCII nor a Latin letter with a mark: a
///   letter of another alphabet can look like one of ours, and a control or direction
///   character can reorder what is read;
/// - one of the [`RESERVED_WORDS`] stands in it as a word: the text is split at spaces and
///   punctuation, and a piece that is the word counts ("Tested", "well-tested"; not
///   "untested");
/// - one of the project's two names stands anywhere inside a piece of it that has no space
///   ("HomeSM", "Home-SM", "HomeSMplug"; not "Smart home smoke detector").
///
/// Letters that read as others are folded as for a label's name, and a Latin letter with a
/// mark is read as whichever plain letter makes a word.
#[must_use]
pub fn reads_as_reserved(text: &str) -> bool {
    if text
        .chars()
        .any(|c| !(c == ' ' || c.is_ascii_graphic() || is_marked_latin(c)))
    {
        return true;
    }
    holds_reserved_word(text)
}

/// Whether one of the [`RESERVED_WORDS`] stands in a text of several words, as
/// [`reads_as_reserved`] looks for it: a word as a word, the project's two names also inside
/// a piece with no space. Characters of other alphabets are not judged here.
pub(crate) fn holds_reserved_word(text: &str) -> bool {
    let words: Vec<(&str, Vec<Letter>)> = RESERVED_WORDS
        .iter()
        .map(|word| (*word, folded(word.chars())))
        .collect();
    let is_letter = |c: char| c.is_ascii_alphanumeric() || c == '|' || is_marked_latin(c);
    text.split(' ').filter(|token| !token.is_empty()).any(|token| {
        let whole = token
            .split(|c: char| !is_letter(c))
            .filter(|piece| !piece.is_empty())
            .any(|piece| {
                let piece = folded(piece.chars());
                words.iter().any(|(_, word)| same(&piece, word))
            });
        let joined = folded(token.chars().filter(|c| is_letter(*c)));
        whole
            || words
                .iter()
                .any(|(name, word)| JOINED_WORDS.contains(name) && holds(&joined, word))
    })
}

impl Item {
    /// The author of a community item as its label may name them: the catalogue's shown name
    /// when a label may show it, else the login, each held to [`is_label_name`]; the login,
    /// when it is a login, for the address of the author's page. None when the catalogue
    /// names nobody a label may show: such an item is passed over.
    #[must_use]
    pub fn shown_author(&self) -> Option<(&str, Option<&str>)> {
        let author = self.author.as_ref()?;
        let login = author.login.as_deref().filter(|login| is_login(login));
        let name = Some(author.name.as_str())
            .filter(|name| is_label_name(name))
            .or_else(|| login.filter(|login| is_label_name(login)))?;
        Some((name, login))
    }

    /// Whether every version's file is a release's file of the repository the item names, on
    /// `github` (`https://github.com`): its address begins with
    /// `<github>/<owner>/<name>/releases/download/` and names a file below that, by the rule
    /// of [`crate::Sources::takes_file`]. An app is a program, so a home takes one from the
    /// catalogue only when this holds; an item that names no repository has no such files.
    #[must_use]
    pub fn files_are_its_releases(&self, github: &str) -> bool {
        self.repository.as_ref().is_some_and(|repository| {
            let releases = format!("{github}/{}/releases/download/", repository.name);
            self.versions.iter().all(|v| lies_below(&v.url, &releases))
        })
    }

    /// What an official item was tried on, as its page may show it: at most
    /// [`TESTED_WITH_MAX`] entries, each cut to [`TESTED_WITH_LEN_MAX`] characters, without
    /// control characters.
    #[must_use]
    pub fn shown_tested_with(&self) -> Vec<String> {
        self.tested_with
            .iter()
            .take(TESTED_WITH_MAX)
            .map(|text| {
                text.chars()
                    .filter(|c| !c.is_control())
                    .take(TESTED_WITH_LEN_MAX)
                    .collect::<String>()
            })
            .filter(|text| !text.trim().is_empty())
            .collect()
    }
}

/// What every document says of itself.
#[derive(Deserialize)]
struct Header {
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    issued: Option<u64>,
}

impl Catalogue {
    /// Reads the catalogue in `file` at the time `now` (seconds since 1970-01-01 UTC).
    ///
    /// Checked, in this order: the file is within [`CATALOGUE_MAX_BYTES`]; it is JSON whose
    /// `kind` is `catalogue`; its `issued` is not more than
    /// [`ISSUED_AHEAD_MAX_SECONDS`] later than `now`; it has a catalogue's fields within its
    /// limits. A field this version does not know is passed over.
    ///
    /// # Errors
    /// Why the file is refused; see [`Refused`].
    pub fn read(file: &[u8], now: u64) -> Result<Catalogue, Refused> {
        if file.len() > CATALOGUE_MAX_BYTES {
            return Err(Refused::TooLarge {
                limit: CATALOGUE_MAX_BYTES,
            });
        }
        let header: Header = serde_json::from_slice(file).map_err(|e| Refused::Malformed(e.to_string()))?;
        match header.kind.as_deref() {
            Some("catalogue") => {}
            found => {
                return Err(Refused::Kind {
                    found: found.unwrap_or_default().to_owned(),
                });
            }
        }
        let issued = header
            .issued
            .ok_or_else(|| Refused::Document("no issued time".into()))?;
        if issued > now.saturating_add(ISSUED_AHEAD_MAX_SECONDS) {
            return Err(Refused::Ahead { issued });
        }
        let document: Catalogue =
            serde_json::from_slice(file).map_err(|e| Refused::Document(e.to_string()))?;
        document.check().map_err(Refused::Document)?;
        Ok(document)
    }

    /// The item with this id.
    #[must_use]
    pub fn item(&self, id: &str) -> Option<&Item> {
        self.items.iter().find(|item| item.manifest.id == id)
    }

    /// The withdrawal of this version of this item, when it was withdrawn: an installed one
    /// is warned about, and none is installed.
    #[must_use]
    pub fn withdrawal(&self, id: &str, version: &Version) -> Option<&Withdrawn> {
        self.withdrawn
            .iter()
            .find(|w| w.id == id && &w.version == version)
    }

    /// The block this item is under, by its id or by the repository it comes from.
    #[must_use]
    pub fn block(&self, id: &str, repository: Option<&str>) -> Option<&Blocked> {
        self.blocked.iter().find(|b| {
            b.id.as_deref() == Some(id) || (repository.is_some() && b.repository.as_deref() == repository)
        })
    }

    /// The newest version of an item that works with this version of HomeSM and was not
    /// withdrawn.
    #[must_use]
    pub fn newest_for<'a>(&self, item: &'a Item, homesm: &Version) -> Option<&'a ItemVersion> {
        item.versions
            .iter()
            .filter(|v| v.homesm.matches(homesm) && self.withdrawal(&item.manifest.id, &v.version).is_none())
            .max_by(|a, b| a.version.cmp(&b.version))
    }

    /// The checks of the schema that the types do not make: the limits, each item's id, and each
    /// version's address, checksum and size.
    ///
    /// # Errors
    /// What does not hold, in English.
    pub fn check(&self) -> Result<(), String> {
        if self.items.len() > CATALOGUE_ITEMS_MAX {
            return Err(format!("more than {CATALOGUE_ITEMS_MAX} items"));
        }
        if self.withdrawn.len() > WITHDRAWN_MAX {
            return Err(format!("more than {WITHDRAWN_MAX} withdrawn versions"));
        }
        if self.blocked.len() > BLOCKED_MAX {
            return Err(format!("more than {BLOCKED_MAX} blocked items"));
        }
        let mut ids = HashSet::with_capacity(self.items.len());
        for item in &self.items {
            let id = item.manifest.id.as_str();
            if !is_item_id(id) {
                return Err(format!("{id:?} is not an item's id"));
            }
            if !ids.insert(id) {
                return Err(format!("item {id} is listed twice"));
            }
            if let Some(r) = &item.repository
                && !is_repository(&r.name)
            {
                return Err(format!("item {id}: {:?} is not a repository", r.name));
            }
            if item.versions.is_empty() || item.versions.len() > ITEM_VERSIONS_MAX {
                return Err(format!("item {id}: 1 to {ITEM_VERSIONS_MAX} versions"));
            }
            if item
                .versions
                .first()
                .is_none_or(|first| first.version != item.manifest.version)
            {
                return Err(format!("item {id}: the first version is not the manifest's"));
            }
            for (i, version) in item.versions.iter().enumerate() {
                check_download(
                    &version.url,
                    &version.sha256,
                    Digest::Sha256,
                    version.size,
                    ITEM_FILE_MAX_BYTES,
                )
                .map_err(|what| format!("item {id} {}: {what}", version.version))?;
                if item.versions.iter().take(i).any(|v| v.version == version.version) {
                    return Err(format!("item {id}: version {} is listed twice", version.version));
                }
            }
        }
        for withdrawn in &self.withdrawn {
            if !is_item_id(&withdrawn.id) {
                return Err(format!("withdrawn: {:?} is not an item's id", withdrawn.id));
            }
            if withdrawn
                .reason
                .as_ref()
                .is_some_and(|reason| reason.len() > REASON_MAX_LEN)
            {
                return Err(format!("withdrawn {}: the reason is too long", withdrawn.id));
            }
        }
        for blocked in &self.blocked {
            if blocked.id.as_deref().is_some_and(|id| !is_item_id(id)) {
                return Err(format!("blocked: {:?} is not an item's id", blocked.id));
            }
            if blocked.repository.as_deref().is_some_and(|r| !is_repository(r)) {
                return Err(format!("blocked: {:?} is not a repository", blocked.repository));
            }
            if blocked.id.is_none() && blocked.repository.is_none() {
                return Err("blocked: an entry names nothing".into());
            }
            if blocked.reason.as_ref().is_some_and(|r| r.len() > REASON_MAX_LEN) {
                return Err("blocked: a reason is too long".into());
            }
        }
        Ok(())
    }
}
