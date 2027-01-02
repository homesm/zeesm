//! The channel document: which release a channel offers, and the file of each platform
//! (docs/contracts/update-files.md). It is a plain JSON file: a reader takes it for what the
//! address it came from says, and holds it to the document's rules and to the places a
//! release's files may come from ([`Sources`]).

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::Error;
use crate::json;
use crate::version::Version;

/// The largest a channel file may be: 128 KiB. A caller reads no more than this.
pub const CHANNEL_MAX_BYTES: usize = 128 * 1024;

/// The most files a channel document lists.
pub const CHANNEL_FILES_MAX: usize = 16;
/// The largest a release file may be: 1 GiB.
pub const RELEASE_FILE_MAX_BYTES: u64 = 1024 * 1024 * 1024;
/// The longest an address in a document may be.
pub(crate) const ADDRESS_MAX_LEN: usize = 500;
/// The most characters of a channel document's `changes`.
pub const CHANGES_MAX_CHARS: usize = 4000;

/// A channel: `dev`, `beta` or `stable`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChannelName {
    /// Every merge.
    Dev,
    /// For those who try a release first, made when somebody asks for it. It offers the higher
    /// of the newest beta and the newest stable release.
    Beta,
    /// A release, made when somebody asks for it.
    Stable,
}

impl ChannelName {
    /// The channel's name as documents and file names write it.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            ChannelName::Dev => "dev",
            ChannelName::Beta => "beta",
            ChannelName::Stable => "stable",
        }
    }
}

impl fmt::Display for ChannelName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ChannelName {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        match s {
            "dev" => Ok(ChannelName::Dev),
            "beta" => Ok(ChannelName::Beta),
            "stable" => Ok(ChannelName::Stable),
            other => Err(format!("{other:?} is not a channel: dev, beta or stable")),
        }
    }
}

/// Where a document's files may come from. The reader names the places; nothing in a document
/// adds one.
///
/// ```
/// use homesm_lists::Sources;
///
/// // A home: the releases of the one repository.
/// let home = Sources { files: &["https://github.com/homesm/homesm/releases/download/"] };
/// // A server: the place its own channel file lies in.
/// let server = Sources { files: &["https://updates.example.org/"] };
/// # assert!(home.takes_file("https://github.com/homesm/homesm/releases/download/v1.0.0/x.tar.gz"));
/// # assert!(!server.takes_file("https://updates.example.net/x"));
/// ```
#[derive(Debug, Clone, Copy)]
pub struct Sources<'a> {
    /// The beginnings of the addresses a file may have, each an `https` address that ends with
    /// `/`: one that does not takes no file.
    pub files: &'a [&'a str],
}

impl Sources<'_> {
    /// Whether a file at `url` comes from here: the address begins with one of the beginnings,
    /// and what follows names a file below it. The scheme, the host and the path up to there
    /// are the beginning's own, letter for letter, so no other host, account or port passes. No
    /// step up and nothing a server could read as one follows it: no part between two `/` that
    /// is empty, `.` or `..`, no `\`, no escape (`%2e`, `%2f`, `%5c`) of the three characters
    /// a path is parted by, and no `?` or `#`.
    #[must_use]
    pub fn takes_file(&self, url: &str) -> bool {
        self.files.iter().any(|from| lies_below(url, from))
    }
}

/// Whether the address `url` names a file below `from`, an `https` address that ends with `/`:
/// see [`Sources::takes_file`].
pub(crate) fn lies_below(url: &str, from: &str) -> bool {
    let Some(rest) = url
        .strip_prefix(from)
        .filter(|_| from.starts_with("https://") && from.ends_with('/'))
    else {
        return false;
    };
    let lower = rest.to_ascii_lowercase();
    !rest.contains(['\\', '?', '#'])
        && !["%2e", "%2f", "%5c"].iter().any(|escape| lower.contains(escape))
        && rest.split('/').all(|part| !matches!(part, "" | "." | ".."))
}

/// A channel document (`contracts/schemas/channel.schema.json`). Times are seconds since
/// 1970-01-01 UTC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename = "channel")]
pub struct Channel {
    /// The channel this document is for.
    pub channel: ChannelName,
    /// The version the channel offers.
    pub version: Version,
    /// The commit that version was built from, 7 to 40 hexadecimal digits.
    pub build: String,
    /// When the build was made: the same on every channel. The builds of one version are
    /// ordered by it ([`Channel::compared_with`]); a home keeps it with the build it installs.
    pub made: u64,
    /// When this build reached this channel. For people; nothing is decided by it.
    pub released: u64,
    /// When this document was written. For people: a document does not expire.
    pub issued: u64,
    /// The page of the release notes.
    pub notes: String,
    /// What is new, the text of the release notes: plain text, a line that begins with `- ` a
    /// point of a list. None when the document has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes: Option<String>,
    /// One file for each platform the release was built for.
    pub files: Vec<ChannelFile>,
}

/// The file of one platform.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelFile {
    /// The machine it is for, named as `GET /api/v1/system` names its own (`machine.target`),
    /// or `android-app`, the app HomeSM Server.
    pub platform: String,
    /// Where it is fetched from, an `https` address.
    pub url: String,
    /// Its SHA-512 in lower-case hexadecimal.
    pub sha512: String,
    /// Its length in bytes.
    pub size: u64,
}

impl ChannelFile {
    /// Whether a downloaded file is this one: the same SHA-512 and the same length.
    #[must_use]
    pub fn is(&self, sha512: &[u8; 64], size: u64) -> bool {
        same_file(&self.sha512, self.size, sha512, size)
    }
}

/// The program that asks whether a channel offers something newer than itself.
#[derive(Debug, Clone, Copy)]
pub struct Installed<'a> {
    /// Its version.
    pub version: &'a Version,
    /// The commit it was built from, when it knows it.
    pub build: Option<&'a str>,
    /// When its build was made: the `made` of the channel document it was installed from; for
    /// a program that was not installed from one, the time it was built.
    pub made: u64,
}

/// A channel's release beside the installed program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compared {
    /// The channel's release is newer: it is offered.
    Newer,
    /// The channel offers the build that is installed.
    Same,
    /// The channel's release is older than what is installed: nothing is offered.
    Older,
}

/// What a document says of itself, read before the rest.
#[derive(Deserialize)]
struct Header {
    #[serde(default)]
    kind: serde_json::Value,
    #[serde(default)]
    channel: serde_json::Value,
}

impl Channel {
    /// Reads a channel file: the document of `channel`. `from` says where its files may lie.
    ///
    /// Checked, in this order: the file is within [`CHANNEL_MAX_BYTES`]; it is UTF-8 and one
    /// JSON object, with nothing before or after it and no member given twice at any level;
    /// its `kind` is `channel`; its `channel` is the one asked for; it has a channel document's
    /// fields within its limits (a field this version does not know is passed over); every
    /// file's address is one of `from`. One that is not refuses the whole document: nothing of
    /// it is used.
    ///
    /// # Errors
    /// Why the file is refused; see [`Error`].
    pub fn read(file: &[u8], channel: ChannelName, from: &Sources<'_>) -> Result<Channel, Error> {
        if file.len() > CHANNEL_MAX_BYTES {
            return Err(Error::TooLarge {
                limit: CHANNEL_MAX_BYTES,
            });
        }
        json::one_object(file).map_err(Error::Malformed)?;
        let header: Header = serde_json::from_slice(file).map_err(|e| Error::Document(e.to_string()))?;
        let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_owned();
        if header.kind != "channel" {
            return Err(Error::Kind {
                found: text(&header.kind),
            });
        }
        if header.channel != channel.as_str() {
            return Err(Error::Channel {
                found: text(&header.channel),
            });
        }
        let document: Channel = serde_json::from_slice(file).map_err(|e| Error::Document(e.to_string()))?;
        document.check().map_err(Error::Document)?;
        if let Some(other) = document.files.iter().find(|file| !from.takes_file(&file.url)) {
            return Err(Error::Address {
                found: other.url.clone(),
            });
        }
        Ok(document)
    }

    /// The file for a platform, when the release was built for it.
    #[must_use]
    pub fn file_for(&self, platform: &str) -> Option<&ChannelFile> {
        self.files.iter().find(|f| f.platform == platform)
    }

    /// Whether this channel's release is newer than the installed program
    /// (docs/contracts/update-files.md, "Which release is newer"): the version numbers decide;
    /// when they are equal the same commit is the same build, and of two builds of one version
    /// the one made later is the newer. `made` belongs to the build, so the answer is the same
    /// on every channel.
    #[must_use]
    pub fn compared_with(&self, installed: &Installed<'_>) -> Compared {
        match self.version.cmp(installed.version) {
            std::cmp::Ordering::Greater => return Compared::Newer,
            std::cmp::Ordering::Less => return Compared::Older,
            std::cmp::Ordering::Equal => {}
        }
        if installed
            .build
            .is_some_and(|build| same_build(build, &self.build))
        {
            Compared::Same
        } else if self.made > installed.made {
            Compared::Newer
        } else {
            Compared::Older
        }
    }

    /// The checks of the schema that the types do not make.
    pub(crate) fn check(&self) -> Result<(), String> {
        if !is_build(&self.build) {
            return Err("build must be 7 to 40 hexadecimal digits".into());
        }
        if !(self.made <= self.released && self.released <= self.issued) {
            return Err("made, released and issued must be in this order".into());
        }
        if !is_address(&self.notes) {
            return Err("notes must be an https address".into());
        }
        if self
            .changes
            .as_ref()
            .is_some_and(|c| c.is_empty() || c.chars().count() > CHANGES_MAX_CHARS)
        {
            return Err(format!("changes: 1 to {CHANGES_MAX_CHARS} characters"));
        }
        if self.files.is_empty() || self.files.len() > CHANNEL_FILES_MAX {
            return Err(format!("files: 1 to {CHANNEL_FILES_MAX} entries"));
        }
        for (i, file) in self.files.iter().enumerate() {
            if !is_platform(&file.platform) {
                return Err(format!("files/{i}: platform"));
            }
            check_download(
                &file.url,
                &file.sha512,
                Digest::Sha512,
                file.size,
                RELEASE_FILE_MAX_BYTES,
            )
            .map_err(|what| format!("files/{i}: {what}"))?;
            if self.files.iter().take(i).any(|f| f.platform == file.platform) {
                return Err(format!("platform {} is listed twice", file.platform));
            }
        }
        Ok(())
    }
}

/// Two commits name the same build when one is the beginning of the other, and both have
/// the seven digits a commit is shortened to.
fn same_build(a: &str, b: &str) -> bool {
    a.len() >= 7 && b.len() >= 7 && (a.starts_with(b) || b.starts_with(a))
}

fn is_build(build: &str) -> bool {
    (7..=40).contains(&build.len())
        && build
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn is_platform(platform: &str) -> bool {
    let word = |w: &str| {
        !w.is_empty()
            && w.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    };
    platform.len() <= 40 && (2..=4).contains(&platform.split('-').count()) && platform.split('-').all(word)
}

pub(crate) fn is_address(address: &str) -> bool {
    address.len() <= ADDRESS_MAX_LEN
        && address.strip_prefix("https://").is_some_and(|rest| {
            !rest.is_empty()
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\')
        })
}

fn is_hex(hex: &str, len: usize) -> bool {
    hex.len() == len
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The digest a document names a file by: SHA-512 for a release's files, SHA-256 for the
/// marketplace's.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Digest {
    Sha256,
    Sha512,
}

/// What a file to fetch must have: an `https` address, its digest, a length within the limit.
pub(crate) fn check_download(
    url: &str,
    hex: &str,
    digest: Digest,
    size: u64,
    most: u64,
) -> Result<(), &'static str> {
    if !is_address(url) {
        return Err("url must be an https address");
    }
    match digest {
        Digest::Sha256 if !is_hex(hex, 64) => return Err("sha256 must be 64 lower-case hexadecimal digits"),
        Digest::Sha512 if !is_hex(hex, 128) => {
            return Err("sha512 must be 128 lower-case hexadecimal digits");
        }
        _ => {}
    }
    if size == 0 || size > most {
        return Err("size is outside its limit");
    }
    Ok(())
}

/// Whether a file of `found_size` bytes whose digest is `digest` is the one a document names
/// by `hex` and `size`.
pub(crate) fn same_file(hex: &str, size: u64, digest: &[u8], found_size: u64) -> bool {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let (pairs, rest) = hex.as_bytes().as_chunks::<2>();
    size == found_size
        && pairs.len() == digest.len()
        && rest.is_empty()
        && digest.iter().zip(pairs).all(|(byte, [high, low])| {
            Some(high) == DIGITS.get(usize::from(byte >> 4))
                && Some(low) == DIGITS.get(usize::from(byte & 15))
        })
}
