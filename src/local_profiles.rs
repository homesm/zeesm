//! Profiles an administrator installs on one gateway. They form a matching layer after the
//! selected catalog (see `Catalog::resolve_with`) and are stored with their source in the
//! gateway database; the actor keeps the parsed profiles and their metadata.
use crate::profiles::{Catalog, LOCAL_LIMIT, LOCAL_PREFIX, Profile};
use crate::storage::local_profiles::Record;
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;

/// Source bytes of one local profile.
pub const SOURCE_BYTES: usize = 64 * 1024;

/// Parse profile source and apply the local rules: a `local.` ID and a model in every
/// matcher.
pub fn parse(source: &str) -> Result<Profile> {
    ensure!(
        source.len() <= SOURCE_BYTES,
        "profile source exceeds 64 KiB"
    );
    let profile = Profile::parse(source)?;
    ensure!(
        profile.id.starts_with(LOCAL_PREFIX) && profile.id.len() > LOCAL_PREFIX.len(),
        "local profile IDs start with {LOCAL_PREFIX}"
    );
    ensure!(
        profile.matches.iter().all(|m| m.model.is_some()),
        "every matcher of a local profile names a model"
    );
    Ok(profile)
}
pub fn digest(source: &str) -> String {
    hex::encode(Sha256::digest(source.as_bytes()))
}
/// What the gateway keeps of one installed profile, without its source.
#[derive(Clone, Debug)]
pub struct Installed {
    pub id: String,
    pub version: String,
    pub sha256: String,
    pub installed_at: String,
    pub installed_by: String,
    pub vendor: String,
    pub model: String,
    pub description: String,
    /// Why a stored profile no longer validates; such a profile matches no device.
    pub error: Option<String>,
}
impl Installed {
    fn new(record: &Record, profile: Result<&Profile, String>) -> Self {
        let (vendor, model, description, error) = match profile {
            Ok(p) => (
                p.vendor.clone(),
                p.model.clone(),
                p.description.clone(),
                None,
            ),
            Err(error) => (String::new(), String::new(), String::new(), Some(error)),
        };
        Self {
            id: record.id.clone(),
            version: record.version.clone(),
            sha256: record.sha256.clone(),
            installed_at: record.installed_at.clone(),
            installed_by: record.installed_by.clone(),
            vendor,
            model,
            description,
            error,
        }
    }
}
/// The installed local profiles: their matching layer and metadata.
#[derive(Clone)]
pub struct Set {
    pub catalog: Arc<Catalog>,
    pub installed: Vec<Installed>,
    profiles: Vec<Profile>,
}
impl Default for Set {
    fn default() -> Self {
        Self {
            catalog: Arc::new(Catalog::local(vec![]).expect("an empty local layer is valid")),
            installed: vec![],
            profiles: vec![],
        }
    }
}
impl Set {
    /// Build the layer from stored rows. A stored profile that no longer validates (a
    /// stricter runtime) stays listed with its error and matches nothing.
    pub(crate) fn load(records: &[Record]) -> Result<Self> {
        let mut installed = vec![];
        let mut profiles = vec![];
        for record in records {
            match parse(&record.source) {
                Ok(profile) if profile.id == record.id && profile.version == record.version => {
                    installed.push(Installed::new(record, Ok(&profile)));
                    profiles.push(profile);
                }
                Ok(_) => {
                    tracing::warn!(profile = %record.id, "stored local profile names another identity; it matches no device");
                    installed.push(Installed::new(
                        record,
                        Err("stored source names another profile identity".into()),
                    ));
                }
                Err(error) => {
                    tracing::warn!(profile = %record.id, %error, "stored local profile no longer validates; it matches no device");
                    installed.push(Installed::new(record, Err(error.to_string())));
                }
            }
        }
        Ok(Self {
            catalog: Arc::new(Catalog::local(profiles.clone())?),
            installed,
            profiles,
        })
    }
    /// A fingerprint of the installed IDs, versions and source hashes, written in decimal like
    /// every other revision the API publishes.
    pub fn revision(&self) -> String {
        let mut hash = Sha256::new();
        for i in &self.installed {
            hash.update(i.id.as_bytes());
            hash.update([0]);
            hash.update(i.version.as_bytes());
            hash.update([0]);
            hash.update(i.sha256.as_bytes());
            hash.update([0]);
        }
        let digest = hash.finalize();
        let mut first = [0u8; 8];
        first.copy_from_slice(&digest[..8]);
        u64::from_be_bytes(first).to_string()
    }
    pub fn get(&self, id: &str) -> Option<&Installed> {
        self.installed.iter().find(|i| i.id == id)
    }
    pub fn profile(&self, id: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == id)
    }
    /// The set with `profile` installed in place of any profile of the same ID.
    pub(crate) fn with(&self, record: &Record, profile: Profile) -> Result<Self> {
        let replacing = self.get(&record.id).is_some();
        ensure!(
            replacing || self.installed.len() < LOCAL_LIMIT,
            "at most {LOCAL_LIMIT} local profiles"
        );
        let mut next = self.clone();
        next.installed.retain(|i| i.id != record.id);
        next.profiles.retain(|p| p.id != record.id);
        next.installed.push(Installed::new(record, Ok(&profile)));
        next.installed.sort_by(|a, b| a.id.cmp(&b.id));
        next.profiles.push(profile);
        next.profiles.sort_by(|a, b| a.id.cmp(&b.id));
        next.catalog = Arc::new(Catalog::local(next.profiles.clone())?);
        Ok(next)
    }
    /// The set without the profile `id`.
    pub fn without(&self, id: &str) -> Result<Self> {
        let mut next = self.clone();
        next.installed.retain(|i| i.id != id);
        next.profiles.retain(|p| p.id != id);
        next.catalog = Arc::new(Catalog::local(next.profiles.clone())?);
        Ok(next)
    }
    pub fn json(&self, installed: &Installed, devices: &[uuid::Uuid]) -> Value {
        json!({"id":installed.id,"version":installed.version,"vendor":installed.vendor,"model":installed.model,
            "description":installed.description,"sha256":installed.sha256,"installed_at":installed.installed_at,
            "installed_by":installed.installed_by,"error":installed.error,"devices":devices})
    }
}
/// The schema path a validation message names, if any.
pub fn error_path(message: &str) -> Option<String> {
    let rest = message.split_once("profile schema violation at ")?.1;
    let quoted = rest.strip_prefix('"')?;
    let end = quoted.find('"')?;
    Some(quoted[..end].to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = r#"schema_version = 1
id = "local.example.switch"
version = "1.0.0"
runtime_api = 1
vendor = "Example"
model = "Switch"
mappings = []

[[matches]]
manufacturer = "Example"
model = "SW1"
endpoint = 1
input_clusters = [0, 6]

[[components]]
key = "settings"
capabilities = ["zeesm.attributes@1"]

[[attributes]]
component = "settings"
endpoint = 1
cluster = 0xFC00
attribute = 1
data_type = 0x20
property = "mode"
access = "read_write"
"#;

    fn record(source: &str, version: &str) -> Record {
        Record {
            id: "local.example.switch".into(),
            version: version.into(),
            sha256: digest(source),
            installed_at: "2026-10-12T20:00:00.000Z".into(),
            installed_by: "admin".into(),
            source: source.into(),
        }
    }

    #[test]
    fn local_rules_require_the_prefix_and_a_model() {
        assert!(parse(SOURCE).is_ok());
        let foreign = SOURCE.replace("local.example.switch", "vendor.example.switch");
        assert!(parse(&foreign).unwrap_err().to_string().contains("local."));
        let modelless = SOURCE.replace("model = \"SW1\"\n", "");
        assert!(
            parse(&modelless)
                .unwrap_err()
                .to_string()
                .contains("names a model")
        );
        let catalog = Catalog::new(vec![parse(SOURCE).unwrap()]);
        assert!(catalog.unwrap_err().to_string().contains("reserved"));
    }

    #[test]
    fn replacing_a_profile_changes_the_revision_and_invalid_rows_match_nothing() {
        let empty = Set::default();
        let first = empty
            .with(&record(SOURCE, "1.0.0"), parse(SOURCE).unwrap())
            .unwrap();
        assert_ne!(first.revision(), empty.revision());
        let newer = SOURCE.replace("version = \"1.0.0\"", "version = \"1.1.0\"");
        let second = first
            .with(&record(&newer, "1.1.0"), parse(&newer).unwrap())
            .unwrap();
        assert_eq!(second.installed.len(), 1);
        assert_eq!(second.installed[0].version, "1.1.0");
        assert_ne!(second.revision(), first.revision());
        assert_eq!(
            second.without("local.example.switch").unwrap().revision(),
            empty.revision()
        );
        let broken = record("schema_version = 2", "1.0.0");
        let loaded = Set::load(&[broken]).unwrap();
        assert!(loaded.installed[0].error.is_some());
        assert!(loaded.catalog.is_empty());
    }

    #[test]
    fn schema_paths_are_read_from_validation_messages() {
        let error = parse(&SOURCE.replace("data_type = 0x20", "data_type = 0x48"))
            .unwrap_err()
            .to_string();
        assert_eq!(
            error_path(&error).as_deref(),
            Some("/attributes/0/data_type")
        );
        assert_eq!(error_path("profile source exceeds 64 KiB"), None);
    }
}
