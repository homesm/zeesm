//! On-demand validation of external, immutable UI package directories.
use anyhow::{Context, Result, ensure};
use axum::{
    Router,
    extract::Request,
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    io::Read,
    path::{Path, PathBuf},
    sync::Arc,
};

const MANIFEST_BYTES: usize = 64 * 1024;
const FILE_BYTES: u64 = 4 * 1024 * 1024;
const PACKAGE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    api_major: u32,
    package_version: String,
    entry: String,
    files: Vec<Asset>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Asset {
    path: String,
    size: u64,
    sha256: String,
}
/// The web UI that came with this program, when an update installed it.
#[cfg(feature = "self-update")]
static OWN: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
/// Serve the web UI in `folder` instead of the configured one, for as long as this process
/// runs: an updated version's API and web UI come from one release.
#[cfg(feature = "self-update")]
pub(crate) fn serve_from(folder: PathBuf) {
    OWN.get_or_init(|| folder);
}
/// The folder of the web UI to serve.
pub(crate) fn folder(config: &crate::config::Config) -> &Path {
    #[cfg(feature = "self-update")]
    if let Some(own) = OWN.get() {
        return own;
    }
    &config.ui.assets_dir
}
pub(crate) struct Package {
    directory: PathBuf,
    paths: BTreeSet<String>,
}
fn base(path: &str) -> &str {
    path.strip_suffix(".br")
        .or_else(|| path.strip_suffix(".gz"))
        .unwrap_or(path)
}
fn text_asset(path: &str) -> bool {
    [".js", ".css", ".html", ".svg"]
        .iter()
        .any(|suffix| path.ends_with(suffix))
}
fn valid_path(path: &str) -> bool {
    if path.len() > 192
        || !path
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'/' | b'-' | b'_' | b'.'))
    {
        return false;
    }
    let parts: Vec<_> = path.split('/').collect();
    if parts.len() > 4 || parts.iter().any(|p| p.is_empty() || p.starts_with('.')) {
        return false;
    }
    let name = base(path);
    if name == "index.html" {
        return true;
    }
    if !name.starts_with("assets/") {
        return false;
    }
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    // Vite's eight-character content hash is part of immutable asset names.
    matches!(
        extension,
        "js" | "css" | "svg" | "png" | "jpg" | "jpeg" | "webp" | "avif" | "ico" | "woff" | "woff2"
    ) && stem
        .rsplit('/')
        .next()
        .is_some_and(|file| file.len() >= 10 && file.as_bytes()[file.len() - 9] == b'-')
}
fn regular(directory: &Path, name: &str, limit: u64) -> Result<std::fs::File> {
    let mut path = directory.to_path_buf();
    let parts: Vec<_> = name.split('/').collect();
    for (i, part) in parts.iter().enumerate() {
        path.push(part);
        let metadata = std::fs::symlink_metadata(&path)?;
        ensure!(
            !metadata.file_type().is_symlink(),
            "UI package members must not be symlinks"
        );
        ensure!(
            if i + 1 == parts.len() {
                metadata.is_file()
            } else {
                metadata.is_dir()
            },
            "invalid UI package member type"
        );
    }
    crate::file_input::open(&path, limit, false)
}
impl Package {
    pub(crate) fn load(directory: &Path) -> Result<Self> {
        let directory = std::fs::canonicalize(directory).context("resolve UI package")?;
        ensure!(directory.is_dir(), "UI assets must be a directory");
        let mut bytes = vec![];
        regular(&directory, "zeesm-ui.json", MANIFEST_BYTES as u64)?
            .take(MANIFEST_BYTES as u64 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() <= MANIFEST_BYTES,
            "UI manifest exceeds byte limit"
        );
        // Never include submitted field names or source excerpts in diagnostics.
        let manifest: Manifest = serde_json::from_slice(&bytes)
            .map_err(|_| anyhow::anyhow!("invalid UI package manifest"))?;
        ensure!(
            manifest.schema_version == 1 && manifest.api_major == 1,
            "incompatible UI package or API major"
        );
        ensure!(
            !manifest.package_version.is_empty()
                && manifest.package_version.len() <= 64
                && manifest
                    .package_version
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'+')),
            "invalid UI package version"
        );
        ensure!(
            manifest.entry == "index.html",
            "unsupported UI entry document"
        );
        ensure!(
            !manifest.files.is_empty() && manifest.files.len() <= 256,
            "UI asset count exceeds limit"
        );
        let mut files = BTreeSet::new();
        let mut total = 0u64;
        for asset in &manifest.files {
            ensure!(
                valid_path(&asset.path) && files.insert(asset.path.as_str()),
                "invalid or duplicate UI asset path"
            );
            ensure!(
                asset.size > 0 && asset.size <= FILE_BYTES,
                "UI asset exceeds byte limit"
            );
            total += asset.size;
            ensure!(total <= PACKAGE_BYTES, "UI package exceeds byte limit");
            ensure!(
                asset.sha256.len() == 64
                    && asset
                        .sha256
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                "invalid UI asset digest"
            );
            if base(&asset.path) == "index.html" {
                ensure!(asset.size <= 64 * 1024, "UI entry exceeds byte limit");
            }
        }
        ensure!(
            files.contains("index.html"),
            "UI entry is missing from manifest"
        );
        for path in &files {
            let original = base(path);
            ensure!(files.contains(original), "orphan UI compression variant");
            if text_asset(original) {
                ensure!(
                    files.contains(format!("{original}.br").as_str())
                        && files.contains(format!("{original}.gz").as_str()),
                    "UI compression variants are missing"
                );
            } else {
                ensure!(*path == original, "unexpected UI compression variant");
            }
        }
        let mut buffer = [0u8; 16 * 1024];
        for asset in &manifest.files {
            let file =
                regular(&directory, &asset.path, asset.size).context("read UI package member")?;
            ensure!(
                file.metadata()?.len() == asset.size,
                "UI asset length mismatch"
            );
            let mut file = file.take(asset.size + 1);
            let mut hash = Sha256::new();
            let mut count = 0;
            loop {
                let read = file.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                count += read as u64;
                hash.update(&buffer[..read]);
            }
            ensure!(
                count == asset.size && hex::encode(hash.finalize()) == asset.sha256,
                "UI asset integrity mismatch"
            );
        }
        // Retain only public filenames; discard digests, manifest and buffers.
        let paths = files
            .into_iter()
            .filter(|path| base(path) == *path)
            .map(|path| format!("/{path}"))
            .collect();
        Ok(Self { directory, paths })
    }
    pub(crate) fn router(self) -> Router {
        let paths = Arc::new(self.paths);
        Router::new()
            .fallback_service(
                tower_http::services::ServeDir::new(self.directory)
                    .precompressed_br()
                    .precompressed_gzip(),
            )
            .layer(middleware::from_fn(move |request: Request, next: Next| {
                let paths = paths.clone();
                async move {
                    let entry = matches!(request.uri().path(), "/" | "/index.html");
                    if !entry && !paths.contains(request.uri().path()) {
                        return axum::http::StatusCode::NOT_FOUND.into_response();
                    }
                    let mut response: Response = next.run(request).await;
                    let cache = if !response.status().is_success()
                        && response.status() != axum::http::StatusCode::NOT_MODIFIED
                    {
                        "no-store"
                    } else if entry {
                        "no-cache"
                    } else {
                        "public, max-age=31536000, immutable"
                    };
                    response
                        .headers_mut()
                        .insert("cache-control", cache.parse().unwrap());
                    response
                }
            }))
    }
}
