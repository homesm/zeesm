//! Offline restore of a validated encrypted gateway archive into a stopped gateway.
//!
//! The operator supplies the archive and its private age identity locally; nothing is
//! uploaded. Restore requires the daemon's data-directory lock, a destination network
//! definition with the archive's network UUID and backend family, no colliding logical
//! identities and capacity in the selected profile. Application records merge in one
//! storage commit, then the coordinator snapshot becomes the network's private recovery
//! checkpoint. It is restorable only when the operator attests that the source radio no
//! longer runs and the archive carries an established counter bound; otherwise devices
//! keep their identities but the radio must be recovered from a fresh source capture or
//! re-paired. Startup with a blank radio then uses the ordinary managed recovery path.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::path::Path;
use uuid::Uuid;

pub struct Options<'a> {
    pub archive: &'a Path,
    pub identity: &'a Path,
    pub config: &'a Path,
    /// The source coordinator has been retired since the export and will not transmit.
    pub source_retired: bool,
}

pub(crate) fn family(backend: &str) -> &str {
    if backend == "ember" { "ezsp" } else { backend }
}

fn collide<'a>(
    target: impl Fn(&Uuid) -> bool,
    mut source: impl Iterator<Item = &'a Uuid>,
    what: &str,
) -> Result<()> {
    if let Some(id) = source.find(|id| target(id)) {
        bail!(
            "destination already contains {what} {id}; restore into a gateway without these records"
        );
    }
    Ok(())
}

/// Merge archived records into the destination. Every logical identity must be new.
pub(crate) fn merge(
    target: &mut crate::model::Inventory,
    source: crate::model::Inventory,
) -> Result<()> {
    collide(
        |id| target.networks.contains_key(id),
        source.networks.keys(),
        "network",
    )?;
    collide(
        |id| target.resources.contains_key(id),
        source.resources.keys(),
        "device",
    )?;
    collide(
        |id| target.removed_resources.contains_key(id),
        source.removed_resources.keys(),
        "removed device",
    )?;
    collide(
        |id| target.groups.contains_key(id),
        source.groups.keys(),
        "group",
    )?;
    collide(
        |id| target.removed_groups.contains_key(id),
        source.removed_groups.keys(),
        "removed group",
    )?;
    collide(
        |id| target.bindings.contains_key(id),
        source.bindings.keys(),
        "binding",
    )?;
    collide(
        |id| target.scenes.contains_key(id),
        source.scenes.keys(),
        "scene",
    )?;
    ensure!(
        source.group_intents.is_empty()
            && source.binding_intents.is_empty()
            && source.scene_intents.is_empty(),
        "archive carries unresolved device intents"
    );
    target.networks.extend(source.networks);
    target.topology.extend(source.topology);
    target.resources.extend(source.resources);
    target.removed_resources.extend(source.removed_resources);
    target.descriptors.extend(source.descriptors);
    target
        .profile_assignments
        .extend(source.profile_assignments);
    target.groups.extend(source.groups);
    target.removed_groups.extend(source.removed_groups);
    target.bindings.extend(source.bindings);
    target.scenes.extend(source.scenes);
    // Observations, operation history and credentials are not restored; devices report again.
    Ok(())
}

pub async fn restore(options: Options<'_>) -> Result<Value> {
    let config = crate::config::Config::load(options.config)?;
    let _lock = crate::data_directory::lock(&config.data_dir)?;
    let (archive, identity) = (options.archive.to_owned(), options.identity.to_owned());
    let bundle = tokio::task::spawn_blocking(move || {
        crate::backup_bundle::validate_file(&archive, &identity)
    })
    .await?
    .map_err(|e| anyhow::anyhow!("archive validation failed: {e}"))?;
    let report = bundle.report();
    let (manifest, inventory, coordinator, native) = bundle.into_parts();
    let network_id = manifest.network_id;
    let configured = config
        .networks
        .iter()
        .find(|n| n.id == network_id)
        .context("add a [[networks]] record with the archived network ID before restoring")?;
    let resolved = config
        .resolved_network(configured)
        .context("assign a coordinator to the restored network before restoring")?;
    ensure!(
        family(&resolved.backend) == family(&manifest.source_backend),
        "destination backend {} cannot take a {} coordinator archive",
        resolved.backend,
        manifest.source_backend
    );
    ensure!(
        !configured.autostart || configured.recovery == crate::config::RecoveryPolicy::RestoreBlank,
        "autostart with manual recovery would start the restored network without its coordinator"
    );
    let (store, loaded) = crate::storage::Store::open(&config.data_dir)?;
    ensure!(
        loaded.restores.is_empty() && loaded.creations.is_empty() && loaded.activation.is_none(),
        "the destination has unresolved recovery, creation or configuration work"
    );
    let mut merged = loaded.inventory;
    let devices = inventory.resources.len();
    merge(&mut merged, inventory)?;
    let limit = config.device_limit();
    ensure!(
        merged.resources.len() <= limit,
        "restored devices exceed the gateway's limit of {limit}"
    );
    let coordinator_id = configured.coordinator_id.unwrap_or(network_id);
    let network = merged
        .networks
        .get_mut(&network_id)
        .context("archive network missing")?;
    network.backend = resolved.backend.clone();
    network.coordinator_id = Some(coordinator_id);
    network.identity_coordinator_id = Some(coordinator_id);
    let network = network.clone();
    let expected = store.configuration(&config).await?;
    store.inventory(merged).await?;
    let bounded = crate::backup_radio::restore_supported(&network.backend)
        && native.as_ref().is_none_or(|n| n.counter_bound.is_some());
    let restorable = options.source_retired && manifest.security_state_complete && bounded;
    let mut checkpoint = crate::recovery::Checkpoint {
        metadata: crate::recovery::Metadata {
            network_id,
            coordinator_id,
            backend: resolved.backend.clone(),
            firmware: manifest.source_firmware.clone(),
            captured_at: manifest.created_at.clone(),
            sha256: String::new(),
            restorable,
        },
        security: coordinator,
        native: native.map(Box::new),
    };
    ensure!(
        checkpoint.matches_network(&network),
        "archived coordinator does not match the archived network identity"
    );
    checkpoint.encoded()?;
    store
        .recovery(crate::recovery::Change::Checkpoint {
            expected,
            value: Box::new(checkpoint),
        })
        .await
        .map_err(|e| {
            anyhow::anyhow!("could not retain the coordinator checkpoint: {}", e.message)
        })?;
    store.shutdown().await?;
    Ok(json!({
        "network_id": network_id,
        "devices_restored": devices,
        "coordinator_checkpoint_restorable": restorable,
        "next_step": if restorable {
            "Start the network with a blank compatible radio; managed recovery writes it before attaching."
        } else if !options.source_retired {
            "The checkpoint is evidence only: confirm the source radio is retired (--source-retired) to allow radio recovery, or attach the original radio."
        } else {
            "The archive lacks complete security state or a counter bound; attach the original radio or re-pair devices."
        },
        "archive": report,
    }))
}
