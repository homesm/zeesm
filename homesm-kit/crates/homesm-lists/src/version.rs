//! Versions and version ranges, as manifests and channel documents write them.

use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The longest a version may be written.
const VERSION_MAX_LEN: usize = 64;

/// A semantic version: `0.4.2`, `1.0.0-rc.1`. Ordered by Semantic Versioning's precedence:
/// the three numbers first; a version with a pre-release part is lower than the same without;
/// pre-release parts are compared identifier by identifier, numbers before words.
#[derive(Debug, Clone)]
pub struct Version {
    text: String,
    numbers: [u32; 3],
}

impl Version {
    /// The version as it was written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    fn pre_release(&self) -> Option<&str> {
        self.text.split_once('-').map(|(_, pre)| pre)
    }
}

impl FromStr for Version {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let bad = || format!("{s:?} is not a version such as 1.4.0");
        if s.len() > VERSION_MAX_LEN {
            return Err(bad());
        }
        let (core, pre) = match s.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (s, None),
        };
        let numbers = numbers(core).ok_or_else(bad)?;
        if let Some(pre) = pre
            && (pre.is_empty()
                || !pre
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-'))
        {
            return Err(bad());
        }
        Ok(Version {
            text: s.to_owned(),
            numbers,
        })
    }
}

/// `1.4.0` as three numbers; each has at most nine digits.
fn numbers(core: &str) -> Option<[u32; 3]> {
    let mut numbers = [0u32; 3];
    let mut parts = core.split('.');
    for number in &mut numbers {
        let part = parts.next()?;
        if part.is_empty() || part.len() > 9 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *number = part.parse().ok()?;
    }
    parts.next().is_none().then_some(numbers)
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.numbers
            .cmp(&other.numbers)
            .then_with(|| match (self.pre_release(), other.pre_release()) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => cmp_pre_release(a, b),
            })
    }
}

fn cmp_pre_release(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.split('.'), b.split('.'));
    loop {
        let ordering = match (a.next(), b.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => match (number(x), number(y)) {
                (Some(x), Some(y)) => x.cmp(&y),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => x.cmp(y),
            },
        };
        if ordering != Ordering::Equal {
            return ordering;
        }
    }
}

/// A pre-release identifier of digits only, as a number.
fn number(identifier: &str) -> Option<u64> {
    (!identifier.is_empty() && identifier.len() <= 18 && identifier.bytes().all(|b| b.is_ascii_digit()))
        .then(|| identifier.parse().ok())
        .flatten()
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Version {}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl Serialize for Version {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.text)
    }
}

impl<'de> Deserialize<'de> for Version {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = std::borrow::Cow::<str>::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// The versions of HomeSM an item works with, as a manifest's `homesm` writes them:
/// `>=0.4.0 <2.0.0`, `>=0.1.0`, `1.2.3` (that version alone).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Range {
    text: String,
    bounds: [Option<Bound>; 2],
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Bound {
    op: Op,
    version: Version,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    Equal,
    Greater,
    GreaterOrEqual,
    Less,
    LessOrEqual,
}

impl Range {
    /// Whether the version is inside the range. A pre-release counts by its precedence:
    /// `1.0.0-rc.1` is below `1.0.0`.
    #[must_use]
    pub fn matches(&self, version: &Version) -> bool {
        self.bounds.iter().flatten().all(|bound| {
            let ordering = version.cmp(&bound.version);
            match bound.op {
                Op::Equal => ordering == Ordering::Equal,
                Op::Greater => ordering == Ordering::Greater,
                Op::GreaterOrEqual => ordering != Ordering::Less,
                Op::Less => ordering == Ordering::Less,
                Op::LessOrEqual => ordering != Ordering::Greater,
            }
        })
    }

    /// The range as it was written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }
}

impl FromStr for Range {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, String> {
        let bad = || format!("{s:?} is not a range of versions such as >=0.4.0 <2.0.0");
        let bound = |part: &str, first: bool| -> Option<Bound> {
            let (op, rest) = [
                (">=", Op::GreaterOrEqual),
                ("<=", Op::LessOrEqual),
                (">", Op::Greater),
                ("<", Op::Less),
                ("=", Op::Equal),
            ]
            .into_iter()
            .find_map(|(sign, op)| part.strip_prefix(sign).map(|rest| (Some(op), rest)))
            .unwrap_or((None, part));
            let op = match op {
                // Only the first part may be a version alone, or `=`.
                Some(Op::Equal) | None if !first => return None,
                Some(op) => op,
                None => Op::Equal,
            };
            let numbers = numbers(rest)?;
            Some(Bound {
                op,
                version: Version {
                    text: rest.to_owned(),
                    numbers,
                },
            })
        };
        if s.len() > 2 * VERSION_MAX_LEN {
            return Err(bad());
        }
        let mut parts = s.split(' ');
        let first = parts.next().and_then(|part| bound(part, true)).ok_or_else(bad)?;
        let second = match parts.next() {
            Some(part) => Some(bound(part, false).ok_or_else(bad)?),
            None => None,
        };
        if parts.next().is_some() {
            return Err(bad());
        }
        Ok(Range {
            text: s.to_owned(),
            bounds: [Some(first), second],
        })
    }
}

impl fmt::Display for Range {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

impl Serialize for Range {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.text)
    }
}

impl<'de> Deserialize<'de> for Range {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = std::borrow::Cow::<str>::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}
