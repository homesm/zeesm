//! Reading a channel's file and fetching a release's file, over HTTPS only. Where a release's
//! file may come from was settled with the channel's file, and its bytes are held against the
//! length and the SHA-512 that file names, so a redirect may lead to any host.
use super::Stopped;
use homesm_lists::ChannelFile;
use sha2::{Digest, Sha512};
use std::{path::Path, time::Duration};
use tokio::io::AsyncWriteExt;

/// The time a channel's file may take to arrive.
const LOOK: Duration = Duration::from_secs(20);
/// The time a release's file may take in all; a connection that stalls for 30 seconds ends.
const DOWNLOAD: Duration = Duration::from_secs(2 * 3600);

pub fn client(roots: &[reqwest::Certificate]) -> reqwest::Result<reqwest::Client> {
    let mut client = reqwest::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::limited(5))
        .no_proxy();
    for root in roots {
        client = client.add_root_certificate(root.clone());
    }
    client.build()
}
/// Why a channel gave no file.
pub enum Missing {
    /// The address has no file for this channel: nothing was released on it yet.
    Nothing,
    Unreachable(String),
}
/// A channel's file as it came, at most one byte more than one may have.
pub async fn channel(client: &reqwest::Client, address: &str) -> Result<Vec<u8>, Missing> {
    let read = async {
        let mut answer = client.get(address).send().await.map_err(unreachable)?;
        if answer.status() == reqwest::StatusCode::NOT_FOUND {
            return Err(Missing::Nothing);
        }
        if !answer.status().is_success() {
            let status = answer.status();
            return Err(Missing::Unreachable(format!(
                "the server answered {status}"
            )));
        }
        let mut file = vec![];
        while let Some(piece) = answer.chunk().await.map_err(unreachable)? {
            let left = homesm_lists::CHANNEL_MAX_BYTES + 1 - file.len();
            file.extend_from_slice(&piece[..piece.len().min(left)]);
            if piece.len() >= left {
                break;
            }
        }
        Ok(file)
    };
    tokio::time::timeout(LOOK, read)
        .await
        .unwrap_or_else(|_| Err(Missing::Unreachable("no answer in time".into())))
}
fn unreachable(error: reqwest::Error) -> Missing {
    Missing::Unreachable(format!("{:#}", anyhow::Error::from(error)))
}
/// Fetch a release's file into a new private file; `progress` is told the bytes so far.
pub async fn release(
    client: &reqwest::Client,
    file: &ChannelFile,
    destination: &Path,
    progress: impl Fn(u64),
) -> Result<(), Stopped> {
    let failed = |error: reqwest::Error| {
        Stopped::new("download", format!("{:#}", anyhow::Error::from(error)))
    };
    let fetch = async {
        let mut answer = client.get(&file.url).send().await.map_err(failed)?;
        if !answer.status().is_success() {
            let status = answer.status();
            return Err(Stopped::new(
                "download",
                format!("the server answered {status}"),
            ));
        }
        let created = crate::catalog_package::create(destination).map_err(Stopped::storage)?;
        let mut output = tokio::fs::File::from_std(created);
        let (mut hash, mut length) = (Sha512::new(), 0);
        while let Some(piece) = answer.chunk().await.map_err(failed)? {
            length += piece.len() as u64;
            if length > file.size {
                break;
            }
            hash.update(&piece);
            output.write_all(&piece).await.map_err(Stopped::storage)?;
            progress(length);
        }
        output.sync_all().await.map_err(Stopped::storage)?;
        if !file.is(&hash.finalize().into(), length) {
            return Err(Stopped::new(
                "damaged",
                format!(
                    "the file is not the release's: {} bytes with SHA-512 {} were expected",
                    file.size, file.sha512
                ),
            ));
        }
        Ok(())
    };
    tokio::time::timeout(DOWNLOAD, fetch)
        .await
        .unwrap_or_else(|_| Err(Stopped::new("download", "it took longer than two hours")))
}
