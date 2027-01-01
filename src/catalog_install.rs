//! On-demand catalog installation: an uploaded package that the configured package list
//! names is unpacked and kept, independently of activation. The shared operation and SQLite
//! worker own its durable outcome.
use crate::{
    app::{Action, App},
    configuration_apply::Command,
    model::*,
    storage::Store,
};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
use uuid::Uuid;

/// Reserved while a package is unpacked: at most 72 MiB of members, and their folders.
pub(crate) const WORK_BYTES: i64 = 80 * 1024 * 1024;
pub(crate) const RECORD_BYTES: usize = 128 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Repository {
    /// The package list the publisher keeps (docs/wire-contracts.md#package-lists).
    pub list_url: String,
}
impl Repository {
    pub(crate) fn validate(&self) -> Result<()> {
        crate::package_list::address(&self.list_url)?;
        Ok(())
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Installed {
    pub generation_id: Uuid,
    pub installed_at: String,
    /// The package's name, length and SHA-512 in the package list.
    pub target: String,
    pub length: u64,
    pub sha512: String,
    pub manifest: crate::catalog_package::Manifest,
}
impl Installed {
    pub fn charge(&self) -> Result<i64> {
        ensure!(
            self.generation_id.get_version_num() == 4,
            "invalid generation ID"
        );
        chrono::DateTime::parse_from_rfc3339(&self.installed_at)?;
        crate::package_list::catalog_target(&self.target)?;
        ensure!(
            crate::package_list::digest(&self.sha512)
                && (1..=crate::catalog_package::PACKAGE_BYTES).contains(&self.length),
            "invalid installed package"
        );
        self.manifest.validate()?;
        // Charge the bounded database record as well as retained members.
        Ok(self
            .manifest
            .files
            .iter()
            .map(|m| m.length as i64)
            .sum::<i64>()
            + RECORD_BYTES as i64)
    }
    pub fn public(&self) -> Value {
        json!({"generation_id":self.generation_id,"installed_at":self.installed_at,
            "package_version":self.manifest.package_version,
            "target":self.target,"sha512":self.sha512,"length":self.length,
            "status":"installed"})
    }
}
pub struct Install {
    pub artifact_id: Uuid,
    pub target: String,
}
pub(crate) enum Request {
    Get(Uuid),
    Reserve(Uuid),
    Finish {
        installed: Box<Installed>,
        operation: Box<Operation>,
    },
    Abandon(Uuid),
    List,
}
impl Request {
    pub fn read_only(&self) -> bool {
        matches!(self, Self::List | Self::Get(_))
    }
}
pub(crate) fn authorize(policy: &crate::permissions::Policy) -> ApiResult<()> {
    policy.require("read")?;
    policy.require("profiles.manage")?;
    if !policy.networks.is_empty() || !policy.resources.is_empty() {
        return Err(ApiError::new(
            403,
            "permission_denied",
            "Catalog installation requires global profile authority.",
        ));
    }
    Ok(())
}
pub(crate) fn lock(directory: &Path) -> Result<std::fs::File> {
    crate::catalog_package::private_directory(directory)?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(directory.join("installation.lock"))?;
    ensure!(
        file.metadata()?.is_file(),
        "invalid catalog installation lock"
    );
    fs2::FileExt::try_lock_exclusive(&file)?;
    Ok(file)
}
struct Owner {
    id: Uuid,
    store: Store,
    lock: Mutex<Option<std::fs::File>>,
    _artifact: crate::artifacts::Lease,
}
impl Drop for Owner {
    fn drop(&mut self) {
        // Recovery may reclaim disk only after the unpacking job has released this
        // owner. A full queue keeps its reservation charged.
        self.lock.get_mut().unwrap().take();
        self.store.abandon_catalog(self.id);
    }
}
async fn control(app: &App, command: Command) -> ApiResult<Value> {
    app.call("admin", Action::ConfigurationControl(command))
        .await
}
/// The administrator reads what to check; the log says what was wrong.
fn failed(error: impl Into<anyhow::Error>) -> ApiError {
    tracing::warn!(error=%format!("{:#}", error.into()), "catalog package not installed");
    ApiError::new(
        422,
        "catalog_verification_failed",
        "The catalog package could not be installed: check the package list, that this is the package it names, and local storage.",
    )
}
pub(crate) async fn execute(
    app: &App,
    config: &crate::config::Config,
    id: Uuid,
    expected: i64,
    input: Install,
) -> ApiResult<()> {
    let authority = control(
        app,
        Command::InstallCheck {
            id,
            expected,
            starting: true,
        },
    )
    .await?;
    let repository = config.catalog_repository.clone().ok_or_else(|| {
        ApiError::new(
            409,
            "catalog_repository_unconfigured",
            "Configure the address of a catalog package list first.",
        )
    })?;
    let lease = app.artifacts.lease(input.artifact_id)?;
    let owner = Arc::new(Owner {
        id,
        store: app.artifacts.store.clone(),
        lock: Mutex::new(None),
        _artifact: lease,
    });
    app.artifacts
        .store
        .artifact(crate::artifacts::Request::Get(input.artifact_id))
        .await?
        .filter(|a| {
            a.ready
                && a.kind == crate::artifacts::Kind::Profile
                && a.expires_at > chrono::Utc::now().timestamp()
                && (authority["admin"] == true || authority["principal"] == a.principal)
        })
        .ok_or_else(|| ApiError::new(404, "not_found", "Usable profile artifact not found."))?;
    app.artifacts.store.catalog(Request::Reserve(id)).await?;
    let source = crate::package_list::Source::open(&repository.list_url)
        .await
        .map_err(failed)?;
    let package = source.find(&input.target).map_err(failed)?.clone();
    control(
        app,
        Command::InstallCheck {
            id,
            expected,
            starting: false,
        },
    )
    .await?;
    let manifest = tokio::task::spawn_blocking({
        let data = config.data_dir.clone();
        let file = app.artifacts.path(input.artifact_id);
        let package = package.clone();
        let owner = owner.clone();
        move || -> Result<_> {
            let directory = data.join("catalogs");
            *owner.lock.lock().unwrap() = Some(lock(&directory)?);
            let generations = directory.join("generations");
            crate::catalog_package::private_directory(&generations)?;
            let manifest =
                crate::catalog_package::unpack(&package, &file, &generations.join(id.to_string()))?;
            #[cfg(unix)]
            for path in [&generations, &directory, &data] {
                std::fs::File::open(path)?.sync_all()?;
            }
            Ok(manifest)
        }
    })
    .await
    .map_err(failed)?
    .map_err(failed)?;
    crate::fault::point("catalog.install.published");
    control(
        app,
        Command::InstallFinish {
            id,
            expected,
            installed: Box::new(Installed {
                generation_id: id,
                installed_at: now(),
                target: package.target,
                length: package.length,
                sha512: package.sha512,
                manifest,
            }),
        },
    )
    .await?;
    Ok(())
}
