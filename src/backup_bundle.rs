//! Authenticated, cross-member backup candidates. No radio or database writes.
//! Catalog claims and archived counters are never destination restore authority.
use crate::{
    backup_application::Snapshot,
    backup_archive::{self, Manifest},
    backup_native_ember::{Extra, Native},
    catalog_selection::{Point, Source},
    coordinator_backup::Backup,
};
use age::secrecy::{ExposeSecret, ExposeSecretMut, SecretBox};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{io::Read, path::Path};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValidationError {
    File,
    Envelope,
    Application,
    Coordinator,
    IdentityMap,
    Catalog,
    Connectors,
    Consistency,
}
impl std::fmt::Display for ValidationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::File => "backup or private identity file is invalid or inaccessible",
            Self::Envelope => {
                "backup encryption, archive structure or integrity verification failed"
            }
            Self::Application => "backup application records are invalid or unsupported",
            Self::Coordinator => "backup coordinator records are invalid or unsupported",
            Self::IdentityMap => "backup identity map is invalid or unsupported",
            Self::Catalog => "backup catalog reference is invalid or unsupported",
            Self::Connectors => "backup connector settings are invalid or unsupported",
            Self::Consistency => "backup members describe inconsistent network or security state",
        })
    }
}
impl std::error::Error for ValidationError {}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CatalogReference {
    pub format: String,
    pub schema_version: u8,
    pub fingerprint: String,
    pub revision: String,
    pub selection: Option<Point>,
    pub trust: String,
}
impl CatalogReference {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.format == "zeesm-catalog-reference"
                && self.schema_version == 1
                && crate::catalog_package::digest(&self.fingerprint)
                && self.revision.len() <= 20
                && self
                    .revision
                    .parse::<i64>()
                    .is_ok_and(|n| n >= 0 && n.to_string() == self.revision)
                && matches!(
                    self.trust.as_str(),
                    "bundled" | "installed" | "unsigned-development"
                ),
            "invalid catalog reference"
        );
        if let Some(point) = &self.selection {
            ensure!(
                point.source.id().get_version_num() == 4
                    && point.fingerprint == self.fingerprint
                    && match point.source {
                        Source::Installed { .. } => self.trust == "installed",
                        Source::Baseline { .. } => self.trust != "installed",
                    },
                "inconsistent catalog selection"
            );
        } else {
            ensure!(
                self.trust != "installed",
                "installed catalog selection missing"
            );
        }
        Ok(())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdentityMap {
    format: String,
    schema_version: u8,
    network_id: Uuid,
    source: String,
    canonical_records: String,
    // Version 1 defines zeesm UUIDs in application.cbor, not imported aliases.
    external_aliases: [(); 0],
}
impl IdentityMap {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.format == "zeesm-identity-map"
                && self.schema_version == 1
                && self.source == "zeesm"
                && self.canonical_records == "application.cbor"
                && self.external_aliases.is_empty(),
            "unsupported identity mapping"
        );
        Ok(())
    }
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectorSettings {
    pub format: String,
    pub schema_version: u8,
    pub network_id: Uuid,
    pub mqtt: MqttSettings,
    pub host_credentials_included: bool,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MqttSettings {
    pub base_topic: String,
    pub discovery: bool,
}
impl ConnectorSettings {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.format == "zeesm-connector-settings"
                && self.schema_version == 1
                && !self.host_credentials_included
                && !self.mqtt.base_topic.is_empty()
                && self.mqtt.base_topic.len() <= 128
                && !self.mqtt.base_topic.contains(['+', '#', '\0'])
                && !self.mqtt.base_topic.ends_with('/'),
            "invalid connector settings"
        );
        Ok(())
    }
}

// No Serialize or Debug: a candidate owns security keys, not a public response.
pub struct Bundle {
    manifest: Manifest,
    application: Snapshot,
    coordinator: Backup,
    native_ember: Option<Extra>,
    catalog: CatalogReference,
    connectors: Option<ConnectorSettings>,
}
impl Bundle {
    /// Consume the validated candidate for local restoration.
    pub(crate) fn into_parts(self) -> (Manifest, crate::model::Inventory, Backup, Option<Extra>) {
        (
            self.manifest,
            self.application.inventory,
            self.coordinator,
            self.native_ember,
        )
    }
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }
    pub fn application(&self) -> &Snapshot {
        &self.application
    }
    pub fn coordinator(&self) -> &Backup {
        &self.coordinator
    }
    pub fn native_ember(&self) -> Option<&Extra> {
        self.native_ember.as_ref()
    }
    pub fn catalog(&self) -> &CatalogReference {
        &self.catalog
    }
    pub fn connectors(&self) -> Option<&ConnectorSettings> {
        self.connectors.as_ref()
    }

    /// Fixed metadata only. Never publish archived capabilities, keys or arbitrary
    /// parser input as authority. A successful report cannot authorize activation.
    pub fn report(&self) -> serde_json::Value {
        let i = &self.application.inventory;
        serde_json::json!({
            "format":"zeesm-backup-validation", "schema_version":1,
            "validation":"archive_consistency", "network_id":self.manifest.network_id,
            "source_backend":self.manifest.source_backend,
            "coordinator_ieee":self.coordinator.coordinator_ieee.external(),
            "channel":self.coordinator.channel,
            "exporter_claims_complete_security":self.manifest.security_state_complete,
            "native_ember_records":self.native_ember.is_some(),
            "catalog_fingerprint":self.catalog.fingerprint,
            "catalog_revision":self.catalog.revision,
            "records":{"devices":i.resources.len(),"removed_devices":i.removed_resources.len(),
                "groups":i.groups.len(),"removed_groups":i.removed_groups.len(),
                "bindings":i.bindings.len(),"scenes":i.scenes.len(),
                "security_devices":self.coordinator.devices.len()},
            "restore_authorized":false,
            "required_destination_checks":["installed_catalog","ownership_and_capacity",
                "backend_and_firmware","security_completeness_and_counter_freshness",
                "current_authority_and_confirmation"]
        })
    }
}

fn json<T: DeserializeOwned>(input: &mut dyn Read, limit: usize) -> Result<T> {
    // Malformed "metadata" may itself contain secrets. Clear the temporary input
    // on both success and failure, and never forward parser excerpts to callers.
    let mut bytes = SecretBox::new(Box::new(Vec::new()));
    input
        .take(limit as u64 + 1)
        .read_to_end(bytes.expose_secret_mut())?;
    ensure!(
        bytes.expose_secret().len() <= limit && crate::json_input::allowed(bytes.expose_secret()),
        "metadata exceeds bounds"
    );
    Ok(serde_json::from_slice(bytes.expose_secret())?)
}
fn family(backend: &str) -> &str {
    if backend == "ember" { "ezsp" } else { backend }
}
fn validate_members(
    manifest: Manifest,
    application: Snapshot,
    portable: Option<Backup>,
    native: Option<Native>,
    identities: IdentityMap,
    catalog: CatalogReference,
    connectors: Option<ConnectorSettings>,
) -> Result<Bundle> {
    let (coordinator, native_ember) = match (portable, native) {
        (Some(portable), Some(native)) => {
            // Both directions require exact counters, unlike a live readback
            // which may legitimately advance counters. Neither proves freshness.
            ensure!(
                crate::backup_radio::restored_matches(&portable, &native.coordinator)
                    && crate::backup_radio::restored_matches(&native.coordinator, &portable),
                "portable and native security records disagree"
            );
            (portable, Some(native.extra))
        }
        (None, Some(native)) => (native.coordinator, Some(native.extra)),
        (Some(portable), None) => (portable, None),
        (None, None) => anyhow::bail!("coordinator records missing"),
    };
    let (_, network) = application
        .inventory
        .networks
        .first_key_value()
        .context("network missing")?;
    ensure!(
        network.id == manifest.network_id
            && identities.network_id == manifest.network_id
            && family(&network.backend) == family(&manifest.source_backend)
            && coordinator.matches_application(network)
            && manifest
                .coordinator_ieee
                .eq_ignore_ascii_case(&coordinator.coordinator_ieee.external())
            && catalog.revision == application.inventory.catalog_revision()
            && connectors
                .as_ref()
                .is_none_or(|c| c.network_id == manifest.network_id),
        "backup member identity mismatch"
    );
    ensure!(
        application.inventory.resources_with_removed().all(|r| !r
            .external_ids
            .ieee()
            .unwrap_or_default()
            .eq_ignore_ascii_case(&manifest.coordinator_ieee)),
        "coordinator cannot be an application device"
    );
    if let Some(extra) = &native_ember {
        ensure!(
            family(&manifest.source_backend) == "ezsp"
                && manifest.source_firmware
                    == format!("EZSP/{}/{:04x}", extra.protocol, extra.stack_version),
            "native coordinator provenance mismatch"
        );
    }
    ensure!(
        (coordinator.stack_specific.zstack.is_none() || manifest.source_backend == "znp")
            && (coordinator.stack_specific.ezsp.is_none()
                || family(&manifest.source_backend) == "ezsp")
            && (coordinator.stack_specific.zhs.is_none() || manifest.source_backend == "zhs"),
        "foreign coordinator security extension"
    );
    // The host stack's portable records alone lack its link-key metadata, tokens and APS
    // counter: complete host-stack security needs its extension.
    ensure!(
        !manifest.security_state_complete
            || manifest.source_backend != "zhs"
            || coordinator.stack_specific.zhs.is_some(),
        "complete host-stack security requires its extension"
    );
    // Capturing the complete Ember state requires more than portable OCB fields.
    // Do not accept an archive's completeness claim when its companion is absent.
    ensure!(
        !manifest.security_state_complete
            || family(&manifest.source_backend) != "ezsp"
            || native_ember.is_some(),
        "complete Ember security requires native records"
    );
    // Authentication tokens are never captured; a record that names some is incomplete.
    ensure!(
        !manifest.security_state_complete
            || native_ember
                .as_ref()
                .is_none_or(|n| n.authentication_tokens.is_empty()),
        "incomplete Ember security claimed complete"
    );
    // Saved runtime status is not present-day radio evidence. Normalize only
    // after all archive members agree, retaining canonical logical identities.
    let application = Snapshot {
        inventory: application.into_candidate()?,
    };
    Ok(Bundle {
        manifest,
        application,
        coordinator,
        native_ember,
        catalog,
        connectors,
    })
}

/// Read-only preflight. Values remain private until authentication, every digest,
/// all bounded typed decoders and cross-member consistency checks have succeeded.
pub fn read(
    input: impl Read,
    identity: &age::x25519::Identity,
) -> std::result::Result<Bundle, ValidationError> {
    let (mut application, mut portable, mut native, mut identities, mut catalog, mut connectors) =
        (None, None, None, None, None, None);
    let (manifest, _) = backup_archive::read(input, identity, |name, input| {
        match name {
            "application.cbor" => {
                application = Some(Snapshot::read(input).map_err(|_| ValidationError::Application)?)
            }
            "coordinator.json" => {
                portable = Some(Backup::read(input).map_err(|_| ValidationError::Coordinator)?)
            }
            "coordinator.native" => {
                native = Some(Native::read(input).map_err(|_| ValidationError::Coordinator)?)
            }
            "identity-map.json" => {
                let value: IdentityMap =
                    json(input, 1024 * 1024).map_err(|_| ValidationError::IdentityMap)?;
                value.validate().map_err(|_| ValidationError::IdentityMap)?;
                identities = Some(value);
            }
            "catalog.json" => {
                let value: CatalogReference =
                    json(input, 64 * 1024).map_err(|_| ValidationError::Catalog)?;
                value.validate().map_err(|_| ValidationError::Catalog)?;
                catalog = Some(value);
            }
            "connectors.json" => {
                let value: ConnectorSettings =
                    json(input, 64 * 1024).map_err(|_| ValidationError::Connectors)?;
                value.validate().map_err(|_| ValidationError::Connectors)?;
                connectors = Some(value);
            }
            _ => return Err(ValidationError::Envelope.into()),
        }
        Ok(())
    })
    .map_err(|e| {
        e.downcast::<ValidationError>()
            .unwrap_or(ValidationError::Envelope)
    })?;
    validate_members(
        manifest,
        application.ok_or(ValidationError::Application)?,
        portable,
        native,
        identities.ok_or(ValidationError::IdentityMap)?,
        catalog.ok_or(ValidationError::Catalog)?,
        connectors,
    )
    .map_err(|_| ValidationError::Consistency)
}

/// Local operator command; never contacts a daemon, broker, publisher or radio.
pub fn validate_file(
    path: &Path,
    identity_path: &Path,
) -> std::result::Result<Bundle, ValidationError> {
    let identity =
        backup_archive::identity_file(identity_path).map_err(|_| ValidationError::File)?;
    let input = crate::file_input::open(path, backup_archive::ENCRYPTED_LIMIT, false)
        .map_err(|_| ValidationError::File)?;
    read(input, &identity)
}
