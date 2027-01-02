//! Durable catalog selection and its single protected rollback point.
use crate::{catalog_install::Installed, model::*, profiles::Catalog};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{Read, Seek, SeekFrom},
    path::Path,
    sync::Arc,
};
use uuid::Uuid;

pub(crate) const STATE_BYTES: usize = 1024 * 1024;
pub(crate) const BASELINE_WORK_BYTES: i64 = 128 * 1024 * 1024;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Source {
    Installed { generation_id: Uuid },
    Baseline { generation_id: Uuid },
}
impl Source {
    pub fn id(&self) -> Uuid {
        match self {
            Self::Installed { generation_id } | Self::Baseline { generation_id } => *generation_id,
        }
    }
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Point {
    pub source: Source,
    pub fingerprint: String,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Previous {
    pub point: Point,
    /// Include automatic assignments explicitly; a later override must not
    /// survive a rollback merely because the earlier map omitted that device.
    pub assignments: BTreeMap<Uuid, Option<String>>,
    /// Only exceptions to deterministic key-derived identities need storage.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub identities: BTreeMap<Uuid, BTreeMap<String, Uuid>>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Baseline {
    pub generation_id: Uuid,
    pub original_fingerprint: String,
    pub trust: String,
    pub content: Option<Content>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Content {
    pub fingerprint: String,
    pub sha256: String,
    pub length: u64,
}
#[derive(Clone, Default, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    pub revision: u64,
    pub active: Option<Point>,
    pub previous: Option<Previous>,
    pub baseline: Option<Baseline>,
    #[serde(default)]
    pub removing: Option<Source>,
}
impl State {
    pub fn protected(&self, source: &Source) -> bool {
        self.active
            .iter()
            .chain(self.previous.iter().map(|p| &p.point))
            .any(|p| &p.source == source)
    }
    pub fn trust(&self) -> &str {
        match self.active.as_ref().map(|p| &p.source) {
            Some(Source::Installed { .. }) => "installed",
            Some(Source::Baseline { .. }) => self
                .baseline
                .as_ref()
                .map_or("unsigned-development", |b| b.trust.as_str()),
            None => "bundled",
        }
    }
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.revision <= i64::MAX as u64,
            "catalog revision exceeds bound"
        );
        ensure!(
            (self.revision == 0) == self.active.is_none(),
            "invalid catalog selection revision"
        );
        ensure!(
            self.active.is_some() == self.previous.is_some(),
            "missing catalog rollback point"
        );
        if let Some(b) = &self.baseline {
            ensure!(
                b.content.is_some() || self.active.is_none(),
                "pending baseline cannot accompany active selection"
            );
            ensure!(
                b.generation_id.get_version_num() == 4
                    && crate::catalog_package::digest(&b.original_fingerprint),
                "invalid baseline identity"
            );
            ensure!(
                matches!(b.trust.as_str(), "bundled" | "unsigned-development"),
                "invalid baseline trust"
            );
            if let Some(c) = &b.content {
                ensure!(
                    crate::catalog_package::digest(&c.fingerprint)
                        && crate::catalog_package::digest(&c.sha256)
                        && (1..=64 * 1024 * 1024).contains(&c.length),
                    "invalid baseline content"
                );
            }
        }
        for p in self
            .active
            .iter()
            .chain(self.previous.iter().map(|p| &p.point))
        {
            ensure!(
                p.source.id().get_version_num() == 4
                    && crate::catalog_package::digest(&p.fingerprint),
                "invalid selected generation"
            );
            if matches!(p.source, Source::Baseline { .. }) {
                ensure!(
                    self.baseline
                        .as_ref()
                        .is_some_and(|b| b.generation_id == p.source.id()
                            && b.content
                                .as_ref()
                                .is_some_and(|c| c.fingerprint == p.fingerprint)),
                    "missing retained baseline"
                );
            }
        }
        if let Some(p) = &self.previous {
            ensure!(
                p.assignments.len() <= 1000,
                "rollback device count exceeds bound"
            );
            ensure!(
                p.assignments
                    .values()
                    .flatten()
                    .all(|s| !s.is_empty() && s.len() <= 512),
                "invalid rollback assignment"
            );
            for (resource, identities) in &p.identities {
                ensure!(
                    p.assignments.contains_key(resource)
                        && identities.len() <= 32
                        && identities.iter().all(|(key, id)| !key.is_empty()
                            && key.len() <= 512
                            && id.get_version_num() == 5)
                        && identities
                            .values()
                            .collect::<std::collections::BTreeSet<_>>()
                            .len()
                            == identities.len(),
                    "invalid rollback component identities"
                );
            }
        }
        if let Some(source) = &self.removing {
            ensure!(
                source.id().get_version_num() == 4 && !self.protected(source),
                "protected or invalid catalog removal"
            );
            if matches!(source, Source::Baseline { .. }) {
                ensure!(
                    self.baseline
                        .as_ref()
                        .is_some_and(|b| b.generation_id == source.id()),
                    "missing baseline removal reservation"
                );
            }
        }
        Ok(())
    }
    pub fn charge(&self) -> i64 {
        let metadata = if self.revision > 0 || self.baseline.is_some() {
            STATE_BYTES as i64
        } else {
            0
        };
        metadata
            + self.baseline.as_ref().map_or(0, |b| {
                b.content
                    .as_ref()
                    .map_or(BASELINE_WORK_BYTES, |c| c.length as i64)
            })
    }
    pub fn public(&self) -> Value {
        json!({"revision":self.revision.to_string(),"active":self.active,"previous":self.previous.as_ref().map(|p|&p.point)})
    }
}

pub(crate) enum Request {
    State,
    BaselineReset,
    BaselineReserve {
        baseline: Baseline,
        candidate: Uuid,
    },
    BaselineFinish(Baseline),
    Commit {
        expected: u64,
        state: Box<State>,
        inventory: Box<Inventory>,
        operation: Box<Operation>,
        installed: Option<Installed>,
    },
}
impl Request {
    pub fn read_only(&self) -> bool {
        matches!(self, Self::State)
    }
}

/// Snapshot the actual loaded generation, including a development
/// catalog. Rollback never relies on the original mutable pathname or a newer
/// executable's bundled profile contents.
pub(crate) fn snapshot(
    directory: &Path,
    catalog: &Catalog,
    mut baseline: Baseline,
) -> Result<Baseline> {
    ensure!(
        hex::encode(catalog.fingerprint()) == baseline.original_fingerprint
            && baseline.content.is_none(),
        "baseline changed"
    );
    let path = directory.join("baseline");
    crate::catalog_package::private_directory(&path)?;
    ensure!(
        std::fs::read_dir(&path)?.next().is_none(),
        "baseline destination is not empty"
    );
    let file = path.join("catalog.cbor");
    catalog.save(&file)?;
    let (opened, length, sha256) = read_baseline(&path)?;
    let saved = Catalog::load_open(opened)?;
    baseline.content = Some(Content {
        fingerprint: hex::encode(saved.fingerprint()),
        sha256,
        length,
    });
    #[cfg(unix)]
    std::fs::File::open(directory)?.sync_all()?;
    Ok(baseline)
}
fn read_baseline(directory: &Path) -> Result<(std::fs::File, u64, String)> {
    ensure!(
        std::fs::symlink_metadata(directory)?.is_dir(),
        "missing baseline directory"
    );
    crate::catalog_package::private_directory(directory)?;
    let names = std::fs::read_dir(directory)?
        .take(2)
        .collect::<std::io::Result<Vec<_>>>()?;
    ensure!(
        names.len() == 1 && names[0].file_name() == "catalog.cbor",
        "unexpected baseline contents"
    );
    let mut file =
        crate::catalog_package::private_member(&directory.join("catalog.cbor"), 64 * 1024 * 1024)?;
    let mut hash = Sha256::new();
    let mut length = 0;
    let mut buffer = [0; 16384];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        length += count as u64;
        ensure!(length <= 64 * 1024 * 1024, "baseline grew beyond bound");
        hash.update(&buffer[..count]);
    }
    file.seek(SeekFrom::Start(0))?;
    Ok((file, length, hex::encode(hash.finalize())))
}
pub(crate) fn load(
    directory: &Path,
    state: &State,
    point: &Point,
    installed: Option<&Installed>,
) -> Result<Catalog> {
    let catalog = match &point.source {
        Source::Installed { generation_id } => {
            let record =
                installed.ok_or_else(|| anyhow::anyhow!("installed generation missing"))?;
            ensure!(
                record.generation_id == *generation_id,
                "generation identity mismatch"
            );
            let parent = directory.join("generations");
            ensure!(
                std::fs::symlink_metadata(&parent)?.is_dir(),
                "missing generations directory"
            );
            crate::catalog_package::private_directory(&parent)?;
            crate::catalog_package::validate_retained(
                &parent.join(generation_id.to_string()),
                &record.manifest,
            )?
        }
        Source::Baseline { generation_id } => {
            let baseline = state
                .baseline
                .as_ref()
                .filter(|b| b.generation_id == *generation_id)
                .ok_or_else(|| anyhow::anyhow!("baseline missing"))?;
            let content = baseline
                .content
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("baseline incomplete"))?;
            let (file, length, hash) = read_baseline(&directory.join("baseline"))?;
            ensure!(
                length == content.length && hash == content.sha256,
                "baseline integrity mismatch"
            );
            Catalog::load_open(file)?
        }
    };
    ensure!(
        hex::encode(catalog.fingerprint()) == point.fingerprint,
        "selected catalog content changed"
    );
    Ok(catalog)
}

pub struct Prepared {
    pub state: State,
    pub plans: crate::configuration_apply::catalog::Prepared,
    pub assignments: BTreeMap<Uuid, Option<String>>,
    pub identities: BTreeMap<Uuid, BTreeMap<String, Uuid>>,
    pub installed: Option<Installed>,
    pub(super) _lock: Arc<std::fs::File>,
}
impl Prepared {
    pub(crate) fn metadata_cost(&self) -> usize {
        fn assignments(map: &BTreeMap<Uuid, Option<String>>) -> usize {
            map.values()
                .map(|v| 160 + v.as_ref().map_or(0, String::capacity))
                .sum()
        }
        fn identities(map: &BTreeMap<Uuid, BTreeMap<String, Uuid>>) -> usize {
            map.values()
                .map(|values| 160 + values.keys().map(|key| 160 + key.capacity()).sum::<usize>())
                .sum()
        }
        // Covers bounded fingerprints, paths, the installation lock and the
        // installation manifest; candidate plans have a separate working set.
        320 * 1024
            + assignments(&self.assignments)
            + identities(&self.identities)
            + self.state.previous.as_ref().map_or(0, |p| {
                assignments(&p.assignments) + identities(&p.identities)
            })
    }
}
