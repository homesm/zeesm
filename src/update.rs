//! The standalone program's own updates (docs/deployment.md#updates).
//!
//! zeesm reads the file of its channel over HTTPS, a minute after it starts, once a day and
//! when an administrator asks, and tells administrators what it offers. An administrator can
//! turn off the looks nobody asked for. Nothing is downloaded until one of them presses
//! Update. Then the release's file for this machine is fetched, held against the length and
//! the SHA-512 in the channel's file and unpacked into the data directory; the database and
//! the configuration are saved; and zeesm starts again as the new version ([`launch`]).
//! Nothing returns to an older version by itself.
//!
//! Limits: one look or install at a time; a channel's file is read at most once a minute and
//! has at most 128 KiB; a release's file has at most the size its channel's file states; the
//! version that runs and the one before it are kept.
mod fetch;
pub mod launch;
pub mod record;
mod unpack;

use crate::model::{ApiError, ApiResult};
use anyhow::{Context, Result};
use homesm_lists::{Channel, ChannelName, Sources};
use launch::Launch;
use record::{Last, Previous, Record, Release};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

/// Where the channels' files are, unless `--updates` names another address.
pub const UPDATES: &str = "https://raw.githubusercontent.com/homesm/zeesm/updates";
/// A release's file is taken from below this address only, whatever a channel's file says.
const RELEASES: &str = "https://github.com/homesm/zeesm/releases/download/";
const FIRST_LOOK: Duration = Duration::from_secs(60);
const DAY: Duration = Duration::from_secs(24 * 3600);
/// The wait before a look by itself, which debug builds let a test shorten through
/// `ZEESM_TEST_UPDATE_LOOK_SECONDS`.
fn wait(usual: Duration) -> Duration {
    #[cfg(debug_assertions)]
    if let Some(seconds) = std::env::var("ZEESM_TEST_UPDATE_LOOK_SECONDS")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        return Duration::from_secs(seconds);
    }
    usual
}
/// A channel's file is read at most this often.
const LOOK_EVERY: Duration = Duration::from_secs(60);
/// The time the new program has to say its version and to check the configuration.
const PROGRAM_TIME: Duration = Duration::from_secs(30);

/// The name a channel's file gives the release for this machine. The SMHUB package's program
/// is a build of its own (`lan-http`), so it has a name of its own.
fn platform() -> String {
    let machine = match std::env::consts::ARCH {
        "arm" => "armv7",
        machine => machine,
    };
    if cfg!(windows) {
        format!("{machine}-windows")
    } else if cfg!(feature = "lan-http") {
        format!("smhub-{machine}-linux-musl")
    } else if cfg!(target_env = "musl") {
        format!("{machine}-linux-musl")
    } else {
        format!("{machine}-linux-gnu")
    }
}

/// What the command line, or `ZEESM_UPDATES`, says about updates. Nothing of it is read from
/// the configuration, which principals with `configuration.manage` can change.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// `<address>/<channel>.json` is read; empty: zeesm never looks.
    pub address: String,
    /// Root certificates trusted besides the built-in ones.
    pub roots: Vec<reqwest::Certificate>,
}
/// The address `--updates` names.
pub fn address(given: &str) -> Result<String, String> {
    let address = given.trim_end_matches('/');
    let usable = reqwest::Url::parse(address).is_ok_and(|url| {
        url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    });
    if address.is_empty() || usable && address.len() <= 400 {
        Ok(address.into())
    } else {
        Err("it must be an https address, or empty to look for no updates".into())
    }
}
/// The certificates of a PEM file (`--extra-roots`).
pub fn roots(path: &Path) -> Result<Vec<reqwest::Certificate>> {
    let pem = crate::file_input::read(path, 1024 * 1024, false)
        .with_context(|| format!("cannot read {}", path.display()))?;
    let roots = reqwest::Certificate::from_pem_bundle(&pem)?;
    anyhow::ensure!(!roots.is_empty(), "{} holds no certificate", path.display());
    Ok(roots)
}

/// Why an install stopped: a word for the web UI, and what happened.
struct Stopped {
    reason: &'static str,
    detail: String,
}
impl Stopped {
    fn new(reason: &'static str, detail: impl Into<String>) -> Self {
        Self {
            reason,
            detail: detail.into(),
        }
    }
    fn storage(error: impl Into<anyhow::Error>) -> Self {
        Self::new("storage", format!("{:#}", error.into()))
    }
}
/// Why a look gave nothing.
#[derive(Clone)]
struct Problem {
    /// `unreachable`, `refused` or `nothing`: nothing was released on the channel yet.
    code: &'static str,
    message: String,
}
/// An install that is running.
struct Progress {
    release: Release,
    state: &'static str,
    done: u64,
    total: u64,
}
struct Status {
    record: Record,
    /// The channel's release, when it is newer than this program.
    offered: Option<Channel>,
    problem: Option<Problem>,
    /// When which channel's file was last read.
    looked: Option<(ChannelName, std::time::Instant, String)>,
    install: Option<Progress>,
}
pub struct Updates {
    options: Options,
    launch: Launch,
    data: PathBuf,
    configuration: PathBuf,
    status: Mutex<Status>,
    /// One look or install at a time.
    working: tokio::sync::Mutex<()>,
    restart: tokio::sync::Notify,
}

impl Updates {
    /// Remove what earlier installs left and begin to look. `data` is locked by this process.
    pub fn start(
        options: Options,
        launch: Launch,
        data: &Path,
        configuration: &Path,
    ) -> Result<Arc<Self>> {
        let record = record::read(data)?;
        if launch.installed_as().installs_itself() {
            record::sweep(data, &record)?;
        }
        let updates = Arc::new(Self {
            options,
            launch,
            data: data.into(),
            configuration: configuration.into(),
            status: Mutex::new(Status {
                record,
                offered: None,
                problem: None,
                looked: None,
                install: None,
            }),
            working: tokio::sync::Mutex::new(()),
            restart: tokio::sync::Notify::new(),
        });
        if !updates.options.address.is_empty() {
            let updates = Arc::downgrade(&updates);
            tokio::spawn(async move {
                tokio::time::sleep(wait(FIRST_LOOK)).await;
                while let Some(updates) = updates.upgrade() {
                    let automatic = updates.status().record.automatic_checks;
                    if automatic {
                        updates.look().await;
                    }
                    drop(updates);
                    tokio::time::sleep(wait(DAY)).await;
                }
            });
        }
        Ok(updates)
    }
    /// An installed update waits for the daemon to start again.
    pub async fn restart(&self) {
        self.restart.notified().await;
    }
    fn status(&self) -> MutexGuard<'_, Status> {
        self.status.lock().unwrap()
    }

    /// What administrators see (`GET /api/v1/update`).
    pub fn view(&self) -> Value {
        let status = self.status();
        let mut view = json!({
            "installed": {"version": env!("CARGO_PKG_VERSION"), "build": option_env!("ZEESM_SOURCE_COMMIT")},
            "installed_as": self.launch.installed_as().as_str(),
            "installs_itself": self.launch.installed_as().installs_itself(),
            "channel": status.record.channel,
            "automatic_checks": status.record.automatic_checks,
            "checked_at": status.looked.as_ref().map(|(_, _, at)| at),
            "available": null, "problem": null, "install": null,
            "previous": status.record.previous.as_ref().map(|previous| &previous.version),
            "last": status.record.last,
        });
        if let Some(offered) = &status.offered {
            let released = i64::try_from(offered.released)
                .ok()
                .and_then(|at| chrono::DateTime::from_timestamp(at, 0));
            view["available"] = json!({
                "version": offered.version.to_string(), "build": offered.build,
                "released_at": released.map(|at| at.to_rfc3339()),
                "notes": offered.notes, "changes": offered.changes,
                // None: the release was not built for this machine.
                "bytes": offered.file_for(&platform()).map(|file| file.size),
            });
        }
        if self.options.address.is_empty() {
            view["problem"] = json!({"code": "off", "message": "zeesm was started without an address for updates"});
        } else if let Some(problem) = &status.problem {
            view["problem"] = json!({"code": problem.code, "message": problem.message});
        }
        if let Some(install) = &status.install {
            view["install"] = json!({
                "version": install.release.version, "state": install.state,
                "bytes_done": install.done, "bytes_total": install.total,
            });
        }
        view
    }

    /// Read the channel's file, unless that was done within the last minute or a look or an
    /// install is running.
    pub async fn look(&self) {
        let Ok(_one) = self.working.try_lock() else {
            return;
        };
        let channel = {
            let status = self.status();
            let recent = status.looked.as_ref().is_some_and(|(channel, at, _)| {
                *channel == status.record.channel && at.elapsed() < LOOK_EVERY
            });
            if self.options.address.is_empty() || recent {
                return;
            }
            status.record.channel
        };
        // The client and its root certificates are in memory only while they are used.
        let read = match fetch::client(&self.options.roots) {
            Ok(client) => self.read(&client, channel).await,
            Err(error) => Err(Problem {
                code: "unreachable",
                message: error.to_string(),
            }),
        };
        let mut status = self.status();
        if status.record.channel != channel {
            return;
        }
        status.looked = Some((channel, std::time::Instant::now(), crate::model::now()));
        status.problem = None;
        match read {
            Ok(offered) => {
                status.offered = offered;
                if let Some(offered) = &status.offered {
                    tracing::info!(version = %offered.version, %channel, "a newer version is available");
                }
            }
            Err(problem) => {
                tracing::info!(%channel, error = %problem.message, "no update could be looked for");
                // What an earlier look offered stays while its address is only out of reach.
                if problem.code != "unreachable" {
                    status.offered = None;
                }
                status.problem = Some(problem);
            }
        }
    }
    /// The channel's release, when it is newer than this program.
    async fn read(
        &self,
        client: &reqwest::Client,
        channel: ChannelName,
    ) -> Result<Option<Channel>, Problem> {
        let address = format!("{}/{channel}.json", self.options.address);
        let file = match fetch::channel(client, &address).await {
            Ok(file) => file,
            Err(fetch::Missing::Nothing) => {
                return Err(Problem {
                    code: "nothing",
                    message: format!("nothing was released on the channel {channel} yet"),
                });
            }
            Err(fetch::Missing::Unreachable(message)) => {
                return Err(Problem {
                    code: "unreachable",
                    message,
                });
            }
        };
        let refused = |message: String| Problem {
            code: "refused",
            message,
        };
        // Whoever serves the channels' files from an address of their own serves the releases
        // below it as well.
        let own = format!("{}/", self.options.address);
        let files = [RELEASES, own.as_str()];
        let files = if self.options.address == UPDATES {
            &files[..1]
        } else {
            &files[..]
        };
        let document = Channel::read(&file, channel, &Sources { files })
            .map_err(|error| refused(error.to_string()))?;
        let ours = record::this_version().map_err(|error| refused(error.to_string()))?;
        Ok((document.version > ours).then_some(document))
    }

    /// Choose the channel, or whether zeesm looks by itself. A channel that was chosen and
    /// looks that were turned on are looked at now.
    pub async fn choose(
        &self,
        channel: Option<ChannelName>,
        automatic_checks: Option<bool>,
    ) -> ApiResult<()> {
        if channel.is_none() && automatic_checks.is_none() {
            return Err(ApiError::invalid("name channel or automatic_checks"));
        }
        {
            let _one = self.working.lock().await;
            let record = {
                let status = self.status();
                if status.install.is_some() {
                    return Err(busy());
                }
                let now = status.record.clone();
                Record {
                    channel: channel.unwrap_or(now.channel),
                    automatic_checks: automatic_checks.unwrap_or(now.automatic_checks),
                    ..now
                }
            };
            self.write(&record)
                .await
                .map_err(|_| ApiError::unavailable())?;
            let mut status = self.status();
            if status.record.channel != record.channel {
                status.offered = None;
                status.problem = None;
                status.looked = None;
            }
            status.record = record;
        }
        if channel.is_some() || automatic_checks == Some(true) {
            self.look().await;
        }
        Ok(())
    }
    async fn write(&self, record: &Record) -> Result<()> {
        let (data, record) = (self.data.clone(), record.clone());
        tokio::task::spawn_blocking(move || record::write(&data, &record)).await?
    }

    /// Begin to install the release the administrator saw; the work goes on in a task.
    pub fn install(self: &Arc<Self>, version: &str, build: &str) -> ApiResult<()> {
        let conflict = |code: &str, message: &str| ApiError::new(409, code, message);
        if !self.launch.installed_as().installs_itself() {
            return Err(conflict(
                "update_unsupported",
                "this copy of zeesm does not install updates",
            ));
        }
        let mut status = self.status();
        if status.install.is_some() {
            return Err(busy());
        }
        let Some(offered) = status
            .offered
            .as_ref()
            .filter(|o| o.version.to_string() == version && o.build == build)
        else {
            return Err(conflict(
                "update_changed",
                "the channel does not offer this version; look again",
            ));
        };
        let Some(file) = offered.file_for(&platform()) else {
            return Err(conflict(
                "update_unsupported",
                "the release has no file for this machine",
            ));
        };
        let release = Release {
            version: version.into(),
            build: build.into(),
        };
        status.install = Some(Progress {
            release: release.clone(),
            state: "downloading",
            done: 0,
            total: file.size,
        });
        drop(status);
        tokio::spawn(self.clone().run(release));
        Ok(())
    }
    async fn run(self: Arc<Self>, release: Release) {
        let _one = self.working.lock().await;
        tracing::info!(version = %release.version, build = %release.build, "installing an update");
        let Err(stopped) = self.steps(&release).await else {
            self.step("restarting");
            self.restart.notify_one();
            return;
        };
        tracing::warn!(version = %release.version, reason = stopped.reason, error = %stopped.detail, "the update was not installed");
        let record = Record {
            last: Some(Last::failed(&release, stopped.reason, &stopped.detail)),
            ..self.status().record.clone()
        };
        let (data, kept) = (self.data.clone(), record.clone());
        let cleaned = tokio::task::spawn_blocking(move || {
            record::write(&data, &kept)?;
            record::sweep(&data, &kept)
        });
        if let Err(error) = cleaned.await.map_err(anyhow::Error::from).flatten() {
            tracing::error!(error = %format!("{error:#}"), "what the update left could not be cleaned up");
        }
        // The install ends for those who watch it once its end is kept and its files are gone.
        let mut status = self.status();
        status.install = None;
        status.record = record;
    }
    fn step(&self, state: &'static str) {
        if let Some(install) = self.status().install.as_mut() {
            install.state = state;
        }
    }
    /// Until the record names the new version, nothing of the running gateway changes.
    async fn steps(&self, release: &Release) -> Result<(), Stopped> {
        // The channel's file is read again: what is installed is what it offers now.
        let channel = self.status().record.channel;
        let client = fetch::client(&self.options.roots)
            .map_err(|error| Stopped::new("download", error.to_string()))?;
        let offered = self.read(&client, channel).await.map_err(|problem| {
            let reason = match problem.code {
                "unreachable" => "download",
                _ => "changed",
            };
            Stopped::new(reason, problem.message)
        })?;
        let file = offered
            .filter(|o| o.version.to_string() == release.version && o.build == release.build)
            .and_then(|o| o.file_for(&platform()).cloned())
            .ok_or_else(|| Stopped::new("changed", "the channel no longer offers this build"))?;
        let download = record::download(&self.data);
        let folder = record::version_folder(&self.data, release).map_err(Stopped::storage)?;
        for left in [&download, &folder] {
            record::remove(left).map_err(Stopped::storage)?;
        }
        std::fs::create_dir_all(record::folder(&self.data)).map_err(Stopped::storage)?;
        fetch::release(&client, &file, &download, |done| {
            if let Some(install) = self.status().install.as_mut() {
                (install.done, install.total) = (done, file.size);
            }
        })
        .await?;
        self.step("unpacking");
        let (from, to) = (download.clone(), folder.clone());
        tokio::task::spawn_blocking(move || {
            unpack::unpack(&from, &to)?;
            record::remove(&from)
        })
        .await
        .map_err(Stopped::storage)?
        .map_err(|error| {
            // A full disk is no fault of the archive.
            let storage = error.chain().any(|cause| {
                cause
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.raw_os_error().is_some())
            });
            let reason = if storage { "storage" } else { "damaged" };
            Stopped::new(reason, format!("{error:#}"))
        })?;
        let program = folder.join(record::PROGRAM);
        let said = ran(&program, &["--version".as_ref()]).await?;
        let expected = format!("zeesm {}", release.version);
        if !said.0 || said.1.trim() != expected {
            return Err(Stopped::new(
                "cannot_run",
                format!("the new program does not say that it is {expected}"),
            ));
        }
        let check = [
            "validate".as_ref(),
            "--config".as_ref(),
            self.configuration.as_os_str(),
        ];
        let accepted = ran(&program, &check).await?;
        if !accepted.0 {
            return Err(Stopped::new("configuration", accepted.1.trim()));
        }
        self.step("saving");
        let running = self.status().record.clone();
        let previous = Previous {
            release: running
                .installed
                .clone()
                .filter(|installed| installed.version == env!("CARGO_PKG_VERSION")),
            version: env!("CARGO_PKG_VERSION").into(),
            storage_schema: crate::storage::SCHEMA,
        };
        let record = Record {
            installed: Some(release.clone()),
            previous: Some(previous),
            last: Some(Last::installed(release)),
            ..running
        };
        let (data, configuration, new) = (
            self.data.clone(),
            self.configuration.clone(),
            record.clone(),
        );
        let release = release.clone();
        tokio::task::spawn_blocking(move || {
            record::save(&data, &configuration, &release)?;
            crate::fault::point("update.saved");
            // From here on the next start runs the new version.
            record::write(&data, &new)?;
            crate::fault::point("update.installed");
            Ok::<_, anyhow::Error>(())
        })
        .await
        .map_err(Stopped::storage)?
        .map_err(Stopped::storage)?;
        self.status().record = record;
        Ok(())
    }
}
fn busy() -> ApiError {
    ApiError::new(409, "update_in_progress", "an update is being installed")
}
/// Run the new program once: whether it succeeded, and what it wrote.
async fn ran(program: &Path, arguments: &[&std::ffi::OsStr]) -> Result<(bool, String), Stopped> {
    let run = tokio::process::Command::new(program)
        .args(arguments)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(PROGRAM_TIME, run)
        .await
        .map_err(|_| Stopped::new("cannot_run", "the new program did not answer in time"))?
        .map_err(|error| {
            Stopped::new(
                "cannot_run",
                format!("the new program cannot be started: {error}"),
            )
        })?;
    let wrote = if output.status.success() {
        output.stdout
    } else {
        output.stderr
    };
    let wrote = String::from_utf8_lossy(&wrote).chars().take(512).collect();
    Ok((output.status.success(), wrote))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn updates_are_read_from_an_https_address_or_not_at_all() {
        for (given, address_) in [
            (UPDATES, UPDATES),
            (
                "https://updates.example.org/zeesm/",
                "https://updates.example.org/zeesm",
            ),
            ("", ""),
        ] {
            assert_eq!(address(given).as_deref(), Ok(address_));
        }
        for given in [
            "http://updates.example.org",
            "https://name:word@updates.example.org",
            "https://updates.example.org/?a=b",
            "https://updates.example.org/#a",
            "updates.example.org",
        ] {
            assert!(address(given).is_err(), "{given}");
        }
    }

    #[test]
    fn this_program_has_a_version_and_a_platform_a_channel_file_can_name() {
        record::this_version().unwrap();
        let platform = platform();
        assert!(platform.len() <= 40 && (2..=4).contains(&platform.split('-').count()));
    }
}
