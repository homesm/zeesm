//! Bounded, manifest-driven catalog extraction. No archive path is trusted.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read, Write},
    path::Path,
};

pub const PACKAGE_BYTES: u64 = 64 * 1024 * 1024;
const CONTENT_BYTES: u64 = 72 * 1024 * 1024;
const TAR_BYTES: u64 = 80 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Member {
    pub path: String,
    pub length: u64,
    pub sha256: String,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub schema_version: u32,
    pub kind: String,
    pub package_version: String,
    pub runtime_api: u32,
    pub catalog_format: u32,
    pub files: Vec<Member>,
}
pub(crate) fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn path(value: &str) -> bool {
    value.len() <= 192
        && value.split('/').count() <= 4
        && value.split('/').all(|p| {
            !p.is_empty()
                && !p.starts_with('.')
                && !p.ends_with('.')
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        })
}
impl Manifest {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.schema_version == 1
                && self.kind == "zeesm-profile-catalog"
                && self.runtime_api == 1
                && self.catalog_format == 2,
            "incompatible catalog package"
        );
        ensure!(
            !self.package_version.is_empty()
                && self.package_version.len() <= 64
                && self
                    .package_version
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+')),
            "invalid package version"
        );
        ensure!(
            (2..=255).contains(&self.files.len()),
            "invalid catalog package member count"
        );
        let mut names = BTreeSet::new();
        let mut total = 0u64;
        for member in &self.files {
            ensure!(
                path(&member.path) && names.insert(&member.path),
                "invalid or duplicate package path"
            );
            let limit = if member.path == "catalog.cbor" {
                PACKAGE_BYTES
            } else {
                ensure!(
                    member.path == "provenance.json" || member.path.starts_with("licenses/"),
                    "unsupported package member"
                );
                if member.path == "provenance.json" {
                    1024 * 1024
                } else {
                    4 * 1024 * 1024
                }
            };
            ensure!(
                member.length > 0 && member.length <= limit && digest(&member.sha256),
                "invalid package member bounds"
            );
            total = total
                .checked_add(member.length)
                .context("package size overflow")?;
        }
        ensure!(
            names.contains(&"catalog.cbor".to_string())
                && names.contains(&"provenance.json".to_string())
                && total <= CONTENT_BYTES,
            "missing catalog/provenance or package exceeds content bound"
        );
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Provenance {
    schema_version: u32,
    sources: Vec<Source>,
    profiles: Vec<Attribution>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Source {
    id: String,
    repository: String,
    revision: String,
    paths: Vec<String>,
    license: String,
    license_file: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Attribution {
    profile_id: String,
    source_ids: Vec<String>,
}
fn provenance(bytes: &[u8], manifest: &Manifest, catalog: &crate::profiles::Catalog) -> Result<()> {
    let provenance: Provenance = serde_json::from_slice(bytes)?;
    ensure!(
        provenance.schema_version == 1
            && (1..=1024).contains(&provenance.sources.len())
            && provenance.profiles.len() == catalog.len(),
        "invalid provenance version or coverage count"
    );
    let mut sources = BTreeSet::new();
    for source in &provenance.sources {
        let url = reqwest::Url::parse(&source.repository)?;
        ensure!(
            !source.id.is_empty()
                && source.id.len() <= 64
                && source
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                && sources.insert(source.id.as_str())
                && source.repository.len() <= 2048
                && (url.scheme() == "https" || source.repository == "urn:zeesm:original")
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
                && matches!(source.revision.len(), 40 | 64)
                && source
                    .revision
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                && (1..=64).contains(&source.paths.len())
                && source.paths.iter().all(|p| path(p))
                && source.paths.iter().collect::<BTreeSet<_>>().len() == source.paths.len(),
            "invalid source provenance"
        );
        ensure!(
            matches!(
                source.license.as_str(),
                "GPL-3.0-or-later"
                    | "Apache-2.0"
                    | "MIT"
                    | "BSD-2-Clause"
                    | "BSD-3-Clause"
                    | "ISC"
                    | "Zlib"
                    | "CC0-1.0"
            ) && source.license_file.starts_with("licenses/")
                && manifest.files.iter().any(|f| f.path == source.license_file),
            "source license needs a supported identifier and packaged notice"
        );
    }
    let profiles: BTreeMap<_, _> = provenance
        .profiles
        .iter()
        .map(|p| (p.profile_id.as_str(), &p.source_ids))
        .collect();
    ensure!(
        profiles.len() == catalog.len(),
        "duplicate profile provenance"
    );
    let mut used = BTreeSet::new();
    for (id, _, _) in catalog.summaries() {
        let origins = profiles.get(id).context("profile provenance missing")?;
        ensure!(
            (1..=16).contains(&origins.len()),
            "profile source count exceeds bounds"
        );
        let mut unique = BTreeSet::new();
        for origin in origins.iter() {
            ensure!(
                sources.contains(origin.as_str()) && unique.insert(origin.as_str()),
                "unknown or duplicate profile source"
            );
            used.insert(origin.as_str());
        }
    }
    ensure!(used == sources, "unused source provenance");
    Ok(())
}

pub(crate) fn private_directory(path: &Path) -> Result<()> {
    if !path.try_exists()? {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(path)?;
    }
    let metadata = std::fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_dir() && !metadata.file_type().is_symlink(),
        "staging directory must not be a link"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        ensure!(
            metadata.uid() == unsafe { libc::geteuid() },
            "staging directory has another owner"
        );
        ensure!(
            metadata.permissions().mode() & 0o077 == 0,
            "staging directory must be owner-only (0700)"
        );
    }
    Ok(())
}
pub(crate) fn create(path: &Path) -> Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    Ok(options.open(path)?)
}

/// Check retained bytes against the manifest in their installation record.
/// The caller must own the private generation and keep its installation lease
/// through consumption. Other processes running as the same user are trusted.
/// The returned lazy catalog keeps the exact verified file handle.
pub fn validate_retained(
    directory: &Path,
    manifest: &Manifest,
) -> Result<crate::profiles::Catalog> {
    use std::io::{Seek, SeekFrom};
    manifest.validate()?;
    let members: BTreeMap<_, _> = manifest
        .files
        .iter()
        .map(|m| (m.path.as_str(), m))
        .collect();
    let mut directories = BTreeSet::new();
    directories.insert(String::new());
    for name in members.keys() {
        let mut prefix = *name;
        while let Some((parent, _)) = prefix.rsplit_once('/') {
            directories.insert(parent.to_owned());
            prefix = parent;
        }
    }
    // Reject an unexpected member before parsing any catalog data. Bound both
    // tree traversal and path retention; never follow a directory or file link.
    fn walk(
        root: &Path,
        relative: &str,
        directories: &BTreeSet<String>,
        members: &BTreeMap<&str, &Member>,
        remaining: &mut usize,
    ) -> Result<()> {
        ensure!(*remaining > 0, "retained tree exceeds traversal bound");
        *remaining -= 1;
        let path = root.join(relative);
        let metadata = std::fs::symlink_metadata(&path)?;
        if metadata.is_dir() {
            ensure!(
                directories.contains(relative),
                "unexpected retained directory"
            );
            private_directory(&path)?;
            for entry in std::fs::read_dir(&path)? {
                let entry = entry?;
                let name = entry.file_name();
                let name = name.to_str().context("non-UTF8 retained member")?;
                ensure!(name.len() <= 192, "retained member name exceeds bound");
                let name = if relative.is_empty() {
                    name.to_owned()
                } else {
                    format!("{relative}/{name}")
                };
                ensure!(name.len() <= 192, "retained path exceeds bound");
                walk(root, &name, directories, members, remaining)?;
            }
        } else {
            ensure!(
                metadata.is_file() && !metadata.file_type().is_symlink(),
                "retained member must be a regular file"
            );
            let limit = members
                .get(relative)
                .context("unexpected retained member")?
                .length;
            private_member(&path, limit)?;
        }
        Ok(())
    }
    walk(directory, "", &directories, &members, &mut 1100)?;
    let mut buffer = [0u8; 16384];
    let mut catalog_file = None;
    let mut provenance_bytes = Vec::new();
    for member in &manifest.files {
        let mut file = private_member(&directory.join(&member.path), member.length)?;
        let mut hash = Sha256::new();
        let mut length = 0u64;
        loop {
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            length += count as u64;
            ensure!(length <= member.length, "retained member grew");
            hash.update(&buffer[..count]);
            if member.path == "provenance.json" {
                provenance_bytes.extend_from_slice(&buffer[..count]);
            }
        }
        ensure!(
            length == member.length && hex::encode(hash.finalize()) == member.sha256,
            "retained member integrity mismatch"
        );
        if member.path == "catalog.cbor" {
            file.seek(SeekFrom::Start(0))?;
            let mut magic = [0; 8];
            file.read_exact(&mut magic)?;
            ensure!(
                &magic == b"ZEESMCT2",
                "retained catalog format does not match manifest"
            );
            file.seek(SeekFrom::Start(0))?;
            catalog_file = Some(file);
        }
    }
    let catalog =
        crate::profiles::Catalog::load_open(catalog_file.context("retained catalog missing")?)?;
    ensure!(
        catalog.owned_bytes() <= 4 * 1024 * 1024,
        "retained catalog index exceeds budget"
    );
    ensure!(
        crate::json_input::allowed(&provenance_bytes),
        "retained provenance nesting exceeds bound"
    );
    provenance(&provenance_bytes, manifest, &catalog)?;
    Ok(catalog)
}
pub(crate) fn private_member(path: &Path, limit: u64) -> Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= limit,
        "invalid retained member type or size"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        ensure!(
            metadata.uid() == unsafe { libc::geteuid() }
                && metadata.permissions().mode() & 0o077 == 0
                && metadata.nlink() == 1,
            "retained member must be private, caller-owned and singly linked"
        );
    }
    Ok(file)
}

/// Unpack a listed package into `destination`, a folder this creates. The bytes unpacked
/// are the bytes checked against the list; nothing is left behind when either fails.
pub fn unpack(
    package: &crate::package_list::Package,
    file: &Path,
    destination: &Path,
) -> Result<Manifest> {
    let mut reader = package.open(file)?;
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(destination)
        .context("the catalog needs a new directory")?;
    let manifest = extract(&mut reader, destination);
    // A file that is not the listed one explains itself better than its broken archive.
    let result = reader.finish().and(manifest);
    if result.is_err() {
        std::fs::remove_dir_all(destination)?;
    }
    result
}
/// Extract into a new, empty, private `destination`; the caller removes it on failure.
fn extract(package: impl Read, destination: &Path) -> Result<Manifest> {
    let mut decoder = zstd::stream::read::Decoder::new(package)?.single_frame();
    decoder.window_log_max(23)?;
    let mut archive = tar::Archive::new(decoder.take(TAR_BYTES + 1));
    let mut entries = archive.entries()?.raw(true);
    let mut first = entries.next().context("package manifest is missing")??;
    ensure!(
        first.header().entry_type().is_file()
            && &*first.path_bytes() == b"manifest.json"
            && first.size() <= 65536,
        "manifest must be the first regular member within 64 KiB"
    );
    let mut bytes = Vec::new();
    first.read_to_end(&mut bytes)?;
    ensure!(
        crate::json_input::allowed(&bytes),
        "manifest JSON exceeds nesting limit"
    );
    let manifest: Manifest = serde_json::from_slice(&bytes)?;
    manifest.validate()?;
    drop(first);
    let mut names = BTreeSet::new();
    let mut buffer = [0u8; 16384];
    for entry in entries {
        let mut entry = entry?;
        ensure!(
            entry.header().entry_type().is_file(),
            "catalog archives accept only regular files"
        );
        let name = std::str::from_utf8(entry.path_bytes().as_ref())?.to_owned();
        let member = manifest
            .files
            .iter()
            .find(|f| f.path == name)
            .context("archive member is absent from manifest")?;
        ensure!(
            names.insert(name.clone()) && entry.size() == member.length,
            "duplicate archive member or length mismatch"
        );
        let output = destination.join(&name);
        private_directory(output.parent().unwrap())?;
        let mut file = create(&output)?;
        let mut hash = Sha256::new();
        let mut length = 0;
        loop {
            let count = entry.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            length += count as u64;
            ensure!(length <= member.length, "archive member grew");
            file.write_all(&buffer[..count])?;
            hash.update(&buffer[..count]);
        }
        ensure!(
            length == member.length && hex::encode(hash.finalize()) == member.sha256,
            "archive member integrity mismatch"
        );
        file.sync_all()?;
    }
    ensure!(
        names.len() == manifest.files.len(),
        "archive omitted a declared member"
    );
    let mut decoded = archive.into_inner();
    // TAR padding must be zero; reject hidden members or a second archive.
    loop {
        let count = decoded.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        ensure!(
            buffer[..count].iter().all(|b| *b == 0),
            "nonzero trailing archive data"
        );
    }
    ensure!(decoded.limit() > 0, "decompressed archive exceeds quota");
    let mut compressed = decoded.into_inner().finish();
    ensure!(
        compressed.read(&mut buffer[..1])? == 0,
        "trailing compressed frame or data"
    );
    let catalog_path = destination.join("catalog.cbor");
    let mut header = [0u8; 8];
    crate::file_input::open(&catalog_path, PACKAGE_BYTES, true)?.read_exact(&mut header)?;
    ensure!(
        &header == b"ZEESMCT2",
        "catalog format does not match manifest"
    );
    let catalog = crate::profiles::Catalog::load(&catalog_path)?;
    ensure!(
        catalog.owned_bytes() <= 4 * 1024 * 1024,
        "catalog index exceeds budget"
    );
    let provenance =
        crate::file_input::read(&destination.join("provenance.json"), 1024 * 1024, false)?;
    ensure!(
        crate::json_input::allowed(&provenance),
        "provenance JSON exceeds nesting limit"
    );
    self::provenance(&provenance, &manifest, &catalog)?;
    #[cfg(unix)]
    {
        // A file's fsync does not make its directory entry durable. Installation
        // can retain this whole tree, including nested license notice paths.
        let mut parents = BTreeSet::new();
        for member in &manifest.files {
            let mut parent = destination.join(&member.path);
            parent.pop();
            while parent != destination {
                parents.insert(parent.clone());
                ensure!(parent.pop(), "invalid catalog directory ancestry");
            }
        }
        for parent in parents.into_iter().rev() {
            std::fs::File::open(parent)?.sync_all()?;
        }
        std::fs::File::open(destination)?.sync_all()?;
    }
    Ok(manifest)
}
