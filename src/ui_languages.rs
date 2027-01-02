//! Optional UI language packs: downloaded on request from a configured source,
//! verified, stored under the data directory and served to browsers as static text.
//!
//! English is the UI source language and needs no pack. A pack only maps English
//! source text to display text; it is untrusted input, validated before storage and
//! rendered by the browser as text, never as markup.
use anyhow::{Context, Result, bail, ensure};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// Source index and stored index ceilings.
const INDEX_BYTES: usize = 64 * 1024;
/// One pack; the browser applies the same ceiling.
pub const PACK_BYTES: usize = 512 * 1024;
const TEXT_CHARS: usize = 2048;
const MESSAGES: usize = 8192;
const LANGUAGES: usize = 32;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub locale: String,
    pub name: String,
    pub file: String,
    pub size: u64,
    pub sha256: String,
    #[serde(default)]
    pub machine_translated: bool,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Index {
    schema_version: u32,
    languages: Vec<Entry>,
}

pub fn valid_locale(locale: &str) -> bool {
    let (language, script) = locale.split_once('-').unwrap_or((locale, ""));
    (2..=3).contains(&language.len())
        && language.bytes().all(|b| b.is_ascii_lowercase())
        && (script.is_empty()
            || script.len() == 4
                && script.as_bytes()[0].is_ascii_uppercase()
                && script.bytes().skip(1).all(|b| b.is_ascii_lowercase()))
        && locale != "en"
}

/// Validate the source URL: canonical HTTPS directory, or literal loopback HTTP for tests.
pub fn source_url(url: &str) -> Result<Url> {
    let parsed = Url::parse(url).context("language pack URL is invalid")?;
    let local = parsed.host_str().is_some_and(|h| {
        h.trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
    });
    ensure!(
        url.len() <= 2048
            && parsed.as_str() == url
            && parsed.path().ends_with('/')
            && (parsed.scheme() == "https" || parsed.scheme() == "http" && local)
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.query().is_none()
            && parsed.fragment().is_none(),
        "language pack URL must be a canonical HTTPS directory ending in /"
    );
    Ok(parsed)
}

/// Check pack contents; returns its display name.
pub fn validate_pack(bytes: &[u8], locale: &str) -> Result<String> {
    ensure!(bytes.len() <= PACK_BYTES, "language pack exceeds 512 KiB");
    ensure!(
        crate::json_input::allowed(bytes),
        "language pack nesting is too deep"
    );
    let pack: Value = serde_json::from_slice(bytes).context("language pack is not JSON")?;
    let object = pack.as_object().context("language pack is not an object")?;
    for key in object.keys() {
        ensure!(
            matches!(
                key.as_str(),
                "schema_version" | "locale" | "name" | "machine_translated" | "messages"
            ),
            "language pack has an unknown field"
        );
    }
    ensure!(
        pack["schema_version"] == 1,
        "unsupported language pack version"
    );
    ensure!(pack["locale"] == locale, "language pack locale differs");
    let name = pack["name"].as_str().context("language pack has no name")?;
    ensure!(
        !name.is_empty() && name.chars().count() <= 64,
        "language name is invalid"
    );
    let messages = pack["messages"]
        .as_object()
        .context("language pack has no messages")?;
    ensure!(
        messages.len() <= MESSAGES,
        "language pack has too many messages"
    );
    let text = |value: &Value| {
        value
            .as_str()
            .is_some_and(|s| s.chars().count() <= TEXT_CHARS)
    };
    for (key, value) in messages {
        ensure!(
            key.chars().count() <= TEXT_CHARS,
            "language pack key is too long"
        );
        let ok = text(value)
            || value.as_object().is_some_and(|forms| {
                forms.get("other").is_some_and(text)
                    && forms.iter().all(|(form, value)| {
                        matches!(
                            form.as_str(),
                            "zero" | "one" | "two" | "few" | "many" | "other"
                        ) && text(value)
                    })
            });
        ensure!(ok, "language pack message is invalid");
    }
    Ok(name.to_owned())
}

pub struct Store {
    directory: PathBuf,
    source: Option<Url>,
    /// Serializes installs and removals; reads use the stored index file.
    changes: tokio::sync::Mutex<()>,
}
impl Store {
    pub fn new(data_dir: &Path, source: Option<&str>) -> Result<Self> {
        let source = source.map(source_url).transpose()?;
        Ok(Self {
            directory: data_dir.join("ui-languages"),
            source,
            changes: tokio::sync::Mutex::new(()),
        })
    }
    pub fn configured(&self) -> bool {
        self.source.is_some()
    }
    pub fn directory(&self) -> &Path {
        &self.directory
    }
    pub async fn installed(&self) -> Result<Vec<Entry>> {
        let path = self.directory.join("index.json");
        match tokio::fs::read(&path).await {
            Ok(bytes) => {
                ensure!(
                    bytes.len() <= INDEX_BYTES,
                    "stored language index is too large"
                );
                Ok(serde_json::from_slice::<Index>(&bytes)?.languages)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
            Err(error) => Err(error.into()),
        }
    }
    async fn fetch(&self, url: Url, limit: usize) -> Result<Vec<u8>> {
        // Built per request: installs are rare, and an idle gateway keeps no TLS client.
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            // Release hosts redirect downloads; never follow a downgrade to HTTP.
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 5 || attempt.url().scheme() != "https" {
                    attempt.stop()
                } else {
                    attempt.follow()
                }
            }))
            .build()?;
        let mut response = client
            .get(url)
            .send()
            .await
            .context("language pack source is unreachable")?;
        ensure!(
            response.status().is_success(),
            "language pack source returned HTTP {}",
            response.status().as_u16()
        );
        ensure!(
            response.content_length().is_none_or(|n| n <= limit as u64),
            "language pack download is too large"
        );
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                bytes.len() + chunk.len() <= limit,
                "language pack download is too large"
            );
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }
    /// Languages offered by the configured source.
    pub async fn available(&self) -> Result<Vec<Entry>> {
        let Some(source) = &self.source else {
            return Ok(vec![]);
        };
        let bytes = self.fetch(source.join("index.json")?, INDEX_BYTES).await?;
        let index: Index =
            serde_json::from_slice(&bytes).context("language index is not valid JSON")?;
        ensure!(
            index.schema_version == 1,
            "unsupported language index version"
        );
        ensure!(
            index.languages.len() <= LANGUAGES,
            "language index lists too many languages"
        );
        for entry in &index.languages {
            ensure!(
                valid_locale(&entry.locale)
                    && entry.file == format!("{}.json", entry.locale)
                    && entry.size <= PACK_BYTES as u64
                    && entry.sha256.len() == 64
                    && entry.sha256.bytes().all(|b| b.is_ascii_hexdigit())
                    && !entry.name.is_empty()
                    && entry.name.chars().count() <= 64,
                "language index entry is invalid"
            );
        }
        Ok(index.languages)
    }
    /// Download, verify and store one pack; replaces an installed version atomically.
    pub async fn install(&self, locale: &str) -> Result<Entry> {
        ensure!(valid_locale(locale), "unsupported language");
        let Some(source) = &self.source else {
            bail!("no language pack source is configured");
        };
        let mut entry = self
            .available()
            .await?
            .into_iter()
            .find(|e| e.locale == locale)
            .context("the language pack source does not offer this language")?;
        let bytes = self.fetch(source.join(&entry.file)?, PACK_BYTES).await?;
        ensure!(
            bytes.len() as u64 == entry.size
                && hex::encode(Sha256::digest(&bytes)) == entry.sha256.to_ascii_lowercase(),
            "language pack does not match its published size and SHA-256"
        );
        entry.name = validate_pack(&bytes, locale)?;
        entry.sha256 = entry.sha256.to_ascii_lowercase();
        let _change = self.changes.lock().await;
        let mut languages = self.installed().await?;
        languages.retain(|e| e.locale != locale);
        ensure!(languages.len() < LANGUAGES, "too many installed languages");
        languages.push(entry.clone());
        languages.sort_by(|a, b| a.locale.cmp(&b.locale));
        let directory = self.directory.clone();
        let file = entry.file.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            std::fs::create_dir_all(&directory)?;
            write(&directory, &file, &bytes)?;
            write(
                &directory,
                "index.json",
                &serde_json::to_vec(&Index {
                    schema_version: 1,
                    languages,
                })?,
            )
        })
        .await??;
        Ok(entry)
    }
    pub async fn remove(&self, locale: &str) -> Result<bool> {
        ensure!(valid_locale(locale), "unsupported language");
        let _change = self.changes.lock().await;
        let mut languages = self.installed().await?;
        let before = languages.len();
        languages.retain(|e| e.locale != locale);
        if languages.len() == before {
            return Ok(false);
        }
        let directory = self.directory.clone();
        let file = format!("{locale}.json");
        tokio::task::spawn_blocking(move || -> Result<()> {
            // Unlist first so a crash never leaves an index entry without its file.
            write(
                &directory,
                "index.json",
                &serde_json::to_vec(&Index {
                    schema_version: 1,
                    languages,
                })?,
            )?;
            match std::fs::remove_file(directory.join(file)) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
                _ => Ok(()),
            }
        })
        .await??;
        Ok(true)
    }
}

/// Write through a synced temporary file and rename it into place.
fn write(directory: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let temporary = directory.join(format!(".{name}.tmp"));
    let mut file = std::fs::File::create(&temporary)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::rename(&temporary, directory.join(name))?;
    #[cfg(unix)]
    std::fs::File::open(directory)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locales_and_urls_are_restricted() {
        for ok in ["de", "pt", "zh-Hans", "fil"] {
            assert!(valid_locale(ok), "{ok}");
        }
        for bad in ["en", "DE", "zh-hans", "de_DE", "../x", "", "zh-Hans-CN"] {
            assert!(!valid_locale(bad), "{bad}");
        }
        assert!(source_url("https://example.org/packs/").is_ok());
        assert!(source_url("http://127.0.0.1:9/packs/").is_ok());
        for bad in [
            "http://example.org/packs/",
            "https://example.org/packs",
            "https://user@example.org/packs/",
            "https://example.org/packs/?x=1",
        ] {
            assert!(source_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn packs_are_validated_as_untrusted_text() {
        let pack = |messages: Value| {
            serde_json::to_vec(&serde_json::json!({"schema_version":1,"locale":"de","name":"Deutsch","machine_translated":true,"messages":messages})).unwrap()
        };
        assert_eq!(
            validate_pack(&pack(serde_json::json!({"Devices":"Geräte","{count} devices":{"one":"{count} Gerät","other":"{count} Geräte"}})), "de").unwrap(),
            "Deutsch"
        );
        assert!(validate_pack(&pack(serde_json::json!({"Devices":"Geräte"})), "fr").is_err());
        assert!(validate_pack(&pack(serde_json::json!({"Devices":1})), "de").is_err());
        assert!(validate_pack(&pack(serde_json::json!({"x":{"one":"a"}})), "de").is_err());
        assert!(
            validate_pack(
                &pack(serde_json::json!({"x":{"other":"a","script":"b"}})),
                "de"
            )
            .is_err()
        );
        assert!(validate_pack(&pack(serde_json::json!({"x":"y".repeat(2049)})), "de").is_err());
        let mut extra: Value = serde_json::from_slice(&pack(serde_json::json!({}))).unwrap();
        extra["html"] = Value::Bool(true);
        assert!(validate_pack(&serde_json::to_vec(&extra).unwrap(), "de").is_err());
        assert!(validate_pack(&vec![b' '; PACK_BYTES + 1], "de").is_err());
    }
}
