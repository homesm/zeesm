//! Why a channel file was refused.

use std::fmt;

/// Why a channel file was refused. [`Error::code`] is stable: an interface shows its own text
/// for it, in the person's language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The file is longer than a channel file may be.
    TooLarge {
        /// The most bytes a channel file may have.
        limit: usize,
    },
    /// The file is not one JSON object in UTF-8, or a member is given twice.
    Malformed(&'static str),
    /// The document is of another kind than a channel document.
    Kind {
        /// The kind the document names; empty when it names none.
        found: String,
    },
    /// The document is another channel's than the one asked for.
    Channel {
        /// The channel the document names; empty when it names none.
        found: String,
    },
    /// The document does not have the fields of a channel document within their limits.
    Document(String),
    /// The document names a file, or an image, that does not come from where HomeSM's releases
    /// lie ([`crate::Sources`]).
    Address {
        /// The address of the file, or the name of the image.
        found: String,
    },
}

impl Error {
    /// A stable word for the case: `too_large`, `malformed`, `kind`, `channel`, `document` or
    /// `address`.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Error::TooLarge { .. } => "too_large",
            Error::Malformed(_) => "malformed",
            Error::Kind { .. } => "kind",
            Error::Channel { .. } => "channel",
            Error::Document(_) => "document",
            Error::Address { .. } => "address",
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::TooLarge { limit } => write!(f, "the channel file is larger than {limit} bytes"),
            Error::Malformed(what) => write!(f, "not a channel file: {what}"),
            Error::Kind { found } if found.is_empty() => {
                f.write_str("the file names no kind, so it is not a channel document")
            }
            Error::Kind { found } => write!(f, "the file is a {found} document, not a channel document"),
            Error::Channel { found } => {
                write!(f, "the file is for the {found} channel, not the one asked for")
            }
            Error::Document(why) => write!(f, "the channel document is not valid: {why}"),
            Error::Address { found } => write!(
                f,
                "the channel document names {found}, which is not where this program takes a release from"
            ),
        }
    }
}

impl std::error::Error for Error {}
