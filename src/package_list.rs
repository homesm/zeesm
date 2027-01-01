//! A list of device catalog packages at one HTTPS address: what zeesm reads to learn which
//! packages there are, and what a file must match before it is used.
//!
//! The list is one JSON document. Its files lie beside it under their target names, so a
//! list cannot send a gateway to another server, and a file is used only with the length
//! and the SHA-512 its entry names (docs/wire-contracts.md#package-lists).
use anyhow::{Context, Result, ensure};
use reqwest::Url;
use serde::Deserialize;
use sha2::{Digest, Sha512};
use std::{io::Read, path::Path, time::Duration};

const LIST_BYTES: usize = 256 * 1024;
const LIST_SECONDS: u64 = 10;
/// A download ends after 15 minutes even while bytes keep arriving slowly.
const DOWNLOAD_SECONDS: u64 = 15 * 60;

#[derive(Deserialize)]
struct Document {
    kind: String,
    format: u32,
    packages: Vec<Package>,
}
/// One file of the list. Members this version does not know are passed over.
#[derive(Clone, Debug, Deserialize)]
pub struct Package {
    /// `profiles/<package>`, relative to the list.
    pub target: String,
    pub length: u64,
    pub sha512: String,
}

pub(crate) fn digest(value: &str) -> bool {
    value.len() == 128
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn components(target: &str) -> bool {
    target.len() <= 192
        && target.ends_with(".tar.zst")
        && target.split('/').all(|s| {
            !s.is_empty()
                && !s.starts_with('.')
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
}
/// `profiles/<package>`, with folders between them if the publisher has any.
pub(crate) fn catalog_target(target: &str) -> Result<()> {
    ensure!(
        target.starts_with("profiles/") && components(target),
        "invalid catalog target name"
    );
    Ok(())
}
/// The address of a list: canonical HTTPS, or HTTP on a literal loopback address.
pub(crate) fn address(value: &str) -> Result<Url> {
    let url = Url::parse(value)?;
    let local = url.host_str().is_some_and(|h| {
        h.trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
    });
    ensure!(
        value.len() <= 2048
            && url.as_str() == value
            && url.path().ends_with(".json")
            && (url.scheme() == "https" || url.scheme() == "http" && local)
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "the package list address must be a canonical HTTPS address of a .json file, or HTTP on a literal loopback address"
    );
    Ok(url)
}

impl Package {
    fn validate(&self) -> Result<()> {
        catalog_target(&self.target)?;
        ensure!(
            (1..=crate::catalog_package::PACKAGE_BYTES).contains(&self.length)
                && digest(&self.sha512),
            "invalid length or SHA-512"
        );
        Ok(())
    }
    /// Read a local copy of this package. The bytes a consumer takes are the bytes that are
    /// checked, so it must not use its result before [`Reader::finish`] succeeds.
    pub fn open(&self, path: &Path) -> Result<Reader<'_>> {
        let file = crate::file_input::open(path, self.length, false).with_context(|| {
            format!(
                "{} is not the listed package {}",
                path.display(),
                self.target
            )
        })?;
        Ok(Reader {
            file,
            check: Check::new(self),
        })
    }
}

/// The length and SHA-512 of the bytes seen so far, against those the list names.
struct Check<'a> {
    package: &'a Package,
    length: u64,
    hash: Sha512,
}
impl<'a> Check<'a> {
    fn new(package: &'a Package) -> Self {
        Self {
            package,
            length: 0,
            hash: Sha512::new(),
        }
    }
    fn update(&mut self, bytes: &[u8]) -> Result<()> {
        self.length += bytes.len() as u64;
        ensure!(
            self.length <= self.package.length,
            "{} is longer than the package list says",
            self.package.target
        );
        self.hash.update(bytes);
        Ok(())
    }
    fn finish(self) -> Result<()> {
        ensure!(
            self.length == self.package.length
                && hex::encode(self.hash.finalize()) == self.package.sha512,
            "{} does not match the length and SHA-512 in the package list",
            self.package.target
        );
        Ok(())
    }
}
pub struct Reader<'a> {
    file: std::fs::File,
    check: Check<'a>,
}
impl Read for Reader<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let count = self.file.read(buffer)?;
        self.check
            .update(&buffer[..count])
            .map_err(std::io::Error::other)?;
        Ok(count)
    }
}
impl Reader<'_> {
    /// Read what the consumer left and compare the whole file with its entry.
    pub fn finish(mut self) -> Result<()> {
        std::io::copy(&mut self, &mut std::io::sink())?;
        self.check.finish()
    }
}

/// A list as it was just read, and where its files lie.
pub struct Source {
    address: Url,
    client: reqwest::Client,
    packages: Vec<Package>,
}
impl Source {
    pub async fn open(address: &str) -> Result<Self> {
        let address = self::address(address)?;
        // No whole-request limit, for packages are megabytes: a stalled connection
        // ends after 30 seconds, and each caller bounds its request. A server may redirect
        // up to five times, only ever to HTTPS.
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .read_timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 5 || attempt.url().scheme() != "https" {
                    attempt.stop()
                } else {
                    attempt.follow()
                }
            }))
            .no_proxy()
            .build()?;
        let packages = tokio::time::timeout(Duration::from_secs(LIST_SECONDS), async {
            let mut response = get(&client, address.clone(), LIST_BYTES as u64).await?;
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await? {
                ensure!(
                    bytes.len() + chunk.len() <= LIST_BYTES,
                    "it is longer than 256 KiB"
                );
                bytes.extend_from_slice(&chunk);
            }
            parse(&bytes)
        })
        .await
        .context("no answer in time")
        .and_then(|result| result)
        .with_context(|| format!("the package list {address} could not be read"))?;
        Ok(Self {
            address,
            client,
            packages,
        })
    }
    pub fn packages(&self) -> &[Package] {
        &self.packages
    }
    pub fn find(&self, target: &str) -> Result<&Package> {
        self.packages
            .iter()
            .find(|package| package.target == target)
            .with_context(|| format!("the package list does not name {target}"))
    }
    /// Download one listed package into a new private file; a failed download removes it.
    pub async fn download(&self, package: &Package, destination: &Path) -> Result<()> {
        let file = crate::catalog_package::create(destination)?;
        let result = tokio::time::timeout(Duration::from_secs(DOWNLOAD_SECONDS), async {
            let address = self.address.join(&package.target)?;
            let mut response = get(&self.client, address, package.length).await?;
            let mut file = tokio::fs::File::from_std(file);
            let mut check = Check::new(package);
            while let Some(chunk) = response.chunk().await? {
                check.update(&chunk)?;
                tokio::io::AsyncWriteExt::write_all(&mut file, &chunk).await?;
            }
            check.finish()?;
            file.sync_all().await?;
            Ok::<_, anyhow::Error>(())
        })
        .await
        .context("the download took longer than 15 minutes")
        .and_then(|result| result);
        if result.is_err() {
            std::fs::remove_file(destination)?;
        }
        result.with_context(|| format!("{} could not be downloaded", package.target))
    }
}
async fn get(client: &reqwest::Client, address: Url, limit: u64) -> Result<reqwest::Response> {
    let response = client.get(address).send().await?;
    ensure!(
        response.status().is_success(),
        "the server answered {}",
        response.status()
    );
    ensure!(
        response.content_length().is_none_or(|n| n <= limit),
        "the server offers more than {limit} bytes"
    );
    Ok(response)
}
/// One entry this version cannot read refuses the whole list: nothing of it is used.
fn parse(bytes: &[u8]) -> Result<Vec<Package>> {
    ensure!(
        crate::json_input::allowed(bytes),
        "JSON exceeds nesting bound"
    );
    let document: Document = serde_json::from_slice(bytes)?;
    ensure!(
        document.kind == "zeesm-packages" && document.format == 1,
        "it is not a package list this version understands"
    );
    let mut targets = std::collections::BTreeSet::new();
    for package in &document.packages {
        package
            .validate()
            .with_context(|| format!("entry {:?}", package.target))?;
        ensure!(
            targets.insert(&package.target),
            "{} is listed twice",
            package.target
        );
    }
    Ok(document.packages)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn entry(target: &str) -> Value {
        json!({"target":target,"length":3,"sha512":hex::encode(Sha512::digest(b"abc"))})
    }
    fn list(packages: Value) -> Result<Vec<Package>> {
        parse(&serde_json::to_vec(
            &json!({"kind":"zeesm-packages","format":1,"packages":packages}),
        )?)
    }

    #[test]
    fn a_list_is_refused_whole_for_one_entry_that_breaks_its_form() {
        let archive = "profiles/zeesm.tar.zst";
        let mut known = entry(archive);
        // A later publisher may add members; what this version reads keeps its meaning.
        known["mirror"] = json!("https://example.invalid/");
        let packages = list(json!([known, entry("profiles/base/catalog.tar.zst")])).unwrap();
        assert_eq!(packages.len(), 2);

        for target in [
            "profiles/../zeesm.tar.zst",
            "profiles/zeesm.deb",
            "/profiles/zeesm.tar.zst",
            "https://example.invalid/zeesm.tar.zst",
            "profiles//catalog.tar.zst",
            "profiles/.hidden.tar.zst",
            "profiles/a b.tar.zst",
            "other/zeesm.tar.zst",
        ] {
            assert!(
                list(json!([entry(archive), entry(target)])).is_err(),
                "{target}"
            );
        }
        for (member, value) in [
            ("length", json!(0)),
            ("length", json!(crate::catalog_package::PACKAGE_BYTES + 1)),
            ("sha512", json!("ab".repeat(32))),
            ("sha512", json!("AB".repeat(64))),
        ] {
            let mut broken = entry(archive);
            broken[member] = value.clone();
            assert!(list(json!([broken])).is_err(), "{member} {value}");
        }
        assert!(list(json!([entry(archive), entry(archive)])).is_err());
        for document in [
            json!({"kind":"zeesm-packages","format":2,"packages":[]}),
            json!({"kind":"channel","format":1,"packages":[]}),
            json!({"kind":"zeesm-packages","packages":[]}),
        ] {
            assert!(parse(&serde_json::to_vec(&document).unwrap()).is_err());
        }
    }

    #[test]
    fn a_list_address_is_canonical_https_or_literal_loopback() {
        for value in [
            "https://example.com/packages.json",
            "http://127.0.0.1:8080/packages.json",
            "http://[::1]:8080/a/packages.json",
        ] {
            assert!(address(value).is_ok(), "{value}");
        }
        for value in [
            "http://example.com/packages.json",
            "http://localhost/packages.json",
            "https://example.com/packages/",
            "https://example.com/packages.json?a=1",
            "https://example.com/packages.json#a",
            "https://user:secret@example.com/packages.json",
            "https://EXAMPLE.com/packages.json",
            "https://example.com/a/../packages.json",
            "file:///packages.json",
        ] {
            assert!(address(value).is_err(), "{value}");
        }
    }

    #[test]
    fn a_reader_passes_only_the_listed_bytes_whatever_its_consumer_read() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("package");
        let package = &list(json!([entry("profiles/a.tar.zst")])).unwrap()[0];
        for (bytes, listed) in [
            (&b"abc"[..], true),
            (b"abd", false),
            (b"ab", false),
            (b"abcd", false),
        ] {
            std::fs::write(&path, bytes).unwrap();
            for taken in 0..=bytes.len() {
                let passed = package.open(&path).and_then(|mut reader| {
                    reader.read_exact(&mut vec![0; taken])?;
                    reader.finish()
                });
                assert_eq!(passed.is_ok(), listed, "{bytes:?} {taken}");
            }
        }
    }
}
