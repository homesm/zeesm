//! The files a home fetches and holds to rules of its own: the update channel documents, which
//! say which release of HomeSM a channel offers (docs/contracts/update-files.md), and the
//! marketplace catalogue, which lists the items and the apps a home can install
//! (docs/contracts/marketplace.md, "The catalogue"). Both are plain JSON files.
//!
//! It has no network and no clock of its own: the caller fetches the bytes and passes the time
//! where one is needed. It only reads: whoever makes the files does it elsewhere
//! (`tools/release/` the channel documents, the marketplace's own repository its catalogue).
//!
//! # Channel documents
//!
//! [`Channel::read`] reads a channel file, holds it to its rules and to the
//! places its files may come from ([`Sources`]), and [`Channel::compared_with`] says which
//! release is the newer: a home never goes back.
//!
//! ```
//! use homesm_lists::{Channel, ChannelName, Compared, Installed, Sources};
//!
//! # fn fetched() -> Vec<u8> { Vec::new() }
//! # let built = 1_794_000_000;
//! # let my_version: homesm_lists::Version = "0.1.0".parse()?;
//! let from = Sources { files: &["https://github.com/homesm/homesm/releases/download/"] };
//! match Channel::read(&fetched(), ChannelName::Stable, &from) {
//!     Ok(channel) => {
//!         // `made`: the `made` of the channel document this program was installed from, or
//!         // the time it was built.
//!         let me = Installed { version: &my_version, build: Some("5728ccb"), made: built };
//!         if channel.compared_with(&me) == Compared::Newer {
//!             let _file = channel.file_for("x86_64-linux-musl");
//!         }
//!     }
//!     // `code()` is the word an interface shows its own text for: "address", "channel" and
//!     // so on.
//!     Err(error) => drop(error.code()),
//! }
//! # Ok::<(), String>(())
//! ```
//!
//! # The catalogue
//!
//! [`Catalogue::read`] reads the catalogue and holds it to its limits and to the reader's time.
//! An app is a program, so a home takes one from HomeSM's own catalogue only when every file of
//! it lies among the releases of the repository the catalogue names for it
//! ([`Item::files_are_its_releases`]).

#[cfg(test)]
mod broken_tests;
mod catalogue;
#[cfg(test)]
mod catalogue_tests;
mod channel;
mod error;
mod json;
mod manifest;
pub mod share;
#[cfg(test)]
mod tests;
mod version;

pub use catalogue::{
    AUTHOR_NAME_MAX, Author, BLOCKED_MAX, Blocked, CATALOGUE_ITEMS_MAX, CATALOGUE_MAX_BYTES, Catalogue,
    ISSUED_AHEAD_MAX_SECONDS, ITEM_FILE_MAX_BYTES, ITEM_VERSIONS_MAX, Item, ItemVersion, Level,
    RESERVED_WORDS, Refused, Repository, TESTED_WITH_LEN_MAX, TESTED_WITH_MAX, WITHDRAWN_MAX, Withdrawn,
    is_label_name, is_login, is_repository, reads_as_reserved,
};
pub use channel::{
    CHANGES_MAX_CHARS, CHANNEL_FILES_MAX, CHANNEL_MAX_BYTES, Channel, ChannelFile, ChannelName, Compared,
    Installed, RELEASE_FILE_MAX_BYTES, Sources,
};
pub use error::Error;
pub use manifest::{Card, ItemKind, Manifest, ManifestFile, Module, Publisher, Runs, is_item_id};
pub use version::{Range, Version};
