//! What a gateway keeps of its own updates in its data directory, the choice of the program
//! that runs, and the way back to the version before.
//!
//! - `update/state.json`: the [`Record`], the commit point of every change;
//! - `versions/<version>-<commit>/`: the version an update installed and the one before it;
//! - `update/before-<version>-<commit>/`: the database and the configuration as they were
//!   before that version first ran.
//!
//! The program that reads the record may be older than the one that wrote it: a reader passes
//! over members it does not know, and a later version only adds some.
use anyhow::{Context, Result, ensure};
use homesm_lists::{ChannelName, Version};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const DIRECTORY: &str = "update";
const VERSIONS: &str = "versions";
const FILE: &str = "state.json";
const BEFORE: &str = "before-";
const DATABASE: &str = "zeesm.sqlite";
const CONFIGURATION: &str = "zeesm.toml";
/// A release's file while it is fetched.
const DOWNLOAD: &str = "download.part";
/// The record is a few hundred bytes.
const RECORD_BYTES: usize = 64 * 1024;
/// The program in a version's directory.
pub const PROGRAM: &str = if cfg!(windows) {
    "zeesm.exe"
} else {
    "bin/zeesm"
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    #[serde(default = "stable")]
    pub channel: ChannelName,
    /// Whether zeesm looks for new versions by itself; an administrator can always ask.
    #[serde(default = "on")]
    pub automatic_checks: bool,
    /// The version that runs in place of the program the machine starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed: Option<Release>,
    /// What ran before it, which `zeesm release rollback` returns to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<Previous>,
    /// How the last install ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<Last>,
}
fn stable() -> ChannelName {
    ChannelName::Stable
}
fn on() -> bool {
    true
}
impl Default for Record {
    fn default() -> Self {
        Self {
            channel: stable(),
            automatic_checks: on(),
            installed: None,
            previous: None,
            last: None,
        }
    }
}
/// A version in `versions/`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
    pub version: String,
    /// The commit it was built from, as its channel file names it.
    pub build: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Previous {
    /// None: the program the machine starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<Release>,
    pub version: String,
    /// The newest storage schema it can open.
    pub storage_schema: i64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Last {
    pub version: String,
    pub build: String,
    pub outcome: Outcome,
    /// Why it failed, as one word for the web UI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub at: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Installed,
    Failed,
}
impl Last {
    pub fn installed(release: &Release) -> Self {
        Self {
            version: release.version.clone(),
            build: release.build.clone(),
            outcome: Outcome::Installed,
            reason: None,
            detail: None,
            at: crate::model::now(),
        }
    }
    pub fn failed(release: &Release, reason: &str, detail: &str) -> Self {
        Self {
            outcome: Outcome::Failed,
            reason: Some(reason.into()),
            detail: Some(detail.chars().take(512).collect()),
            ..Self::installed(release)
        }
    }
}
impl Release {
    /// Its directory in `versions/`; refused when the record or a channel file names something
    /// that is not one plain file name.
    pub fn directory(&self) -> Result<String> {
        let plain = |s: &str, most: usize| {
            (1..=most).contains(&s.len())
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
        };
        ensure!(
            plain(&self.version, 64) && plain(&self.build, 40) && !self.version.starts_with('.'),
            "invalid version or build"
        );
        Ok(format!(
            "{}-{}",
            self.version,
            self.build.get(..12).unwrap_or(&self.build)
        ))
    }
    fn is_newer_than_this_program(&self) -> bool {
        match (self.version.parse::<Version>(), this_version()) {
            (Ok(theirs), Ok(ours)) => theirs > ours,
            _ => false,
        }
    }
}
/// This program's version.
pub fn this_version() -> Result<Version> {
    let version = env!("CARGO_PKG_VERSION");
    version
        .parse()
        .map_err(|error| anyhow::anyhow!("this program's version {version}: {error}"))
}

pub fn folder(data: &Path) -> PathBuf {
    data.join(DIRECTORY)
}
pub fn download(data: &Path) -> PathBuf {
    folder(data).join(DOWNLOAD)
}
/// The directory of a version in `versions/`.
pub fn version_folder(data: &Path, release: &Release) -> Result<PathBuf> {
    Ok(data.join(VERSIONS).join(release.directory()?))
}
/// Where the data as it was before `release` first ran is kept.
pub fn before(data: &Path, release: &Release) -> Result<PathBuf> {
    Ok(folder(data).join(format!("{BEFORE}{}", release.directory()?)))
}

/// The record; the default one when none was written.
pub fn read(data: &Path) -> Result<Record> {
    let path = folder(data).join(FILE);
    if !path.try_exists()? {
        return Ok(Record::default());
    }
    serde_json::from_slice(&crate::file_input::read(&path, RECORD_BYTES, false)?)
        .with_context(|| format!("{} cannot be read", path.display()))
}
/// Replace the record whole. A root command leaves it to the data directory's owner.
pub fn write(data: &Path, record: &Record) -> Result<()> {
    let folder = folder(data);
    std::fs::create_dir_all(&folder)?;
    let temporary = folder.join(format!("{FILE}.new"));
    remove(&temporary)?;
    let mut file = crate::catalog_package::create(&temporary)?;
    #[cfg(unix)]
    crate::data_directory::give_to_owner(&file, data)?;
    serde_json::to_writer_pretty(&mut file, record)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temporary, folder.join(FILE))?;
    sync(&folder)
}
/// Only Unix opens a directory as a file to sync it; Windows refuses that open.
pub fn sync(directory: &Path) -> Result<()> {
    #[cfg(unix)]
    std::fs::File::open(directory)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = directory;
    Ok(())
}
/// Remove a file or a whole directory, if it is there.
pub fn remove(path: &Path) -> Result<()> {
    let removed = match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(error) => Err(error),
    };
    match removed {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(error).with_context(|| format!("cannot remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

/// The version that runs in place of this program, which the machine started: the one an
/// update installed, while it is newer. When this program is the newer one (a newer package was
/// installed, a newer image pulled) or the version's program is gone, the record names none from
/// now on and the versions go.
pub fn newer(data: &Path) -> Result<Option<Release>> {
    let record = read(data)?;
    let Some(release) = &record.installed else {
        return Ok(None);
    };
    let present = || -> Result<bool> { Ok(version_folder(data, release)?.join(PROGRAM).is_file()) };
    if release.is_newer_than_this_program() && present()? {
        return Ok(Some(release.clone()));
    }
    tracing::info!(version = %release.version, "the installed program runs in place of this update");
    // Another gateway that uses this data directory keeps its version's files.
    let _lock = crate::data_directory::lock(data)?;
    write(
        data,
        &Record {
            installed: None,
            previous: None,
            ..record
        },
    )?;
    sweep(data, &Record::default())?;
    Ok(None)
}
/// The machine could not start the program of the version [`newer`] named: it is forgotten, and
/// the last install says so.
pub fn not_started(data: &Path, release: &Release, error: &std::io::Error) -> Result<()> {
    tracing::error!(version = %release.version, %error, "the updated version cannot be started; the installed program runs");
    let record = Record {
        installed: None,
        previous: None,
        last: Some(Last::failed(release, "not_started", &error.to_string())),
        ..read(data)?
    };
    write(data, &record)?;
    sweep(data, &record)
}
/// Remove what the record does not name: an install that was cut off, and versions and saved
/// data nothing returns to.
pub fn sweep(data: &Path, record: &Record) -> Result<()> {
    remove(&download(data))?;
    let mut versions = vec![];
    for release in record
        .installed
        .iter()
        .chain(record.previous.iter().filter_map(|p| p.release.as_ref()))
    {
        versions.push(release.directory()?);
    }
    let saved = match (&record.installed, &record.previous) {
        (Some(installed), Some(_)) => vec![format!("{BEFORE}{}", installed.directory()?)],
        _ => vec![],
    };
    remove_others(&data.join(VERSIONS), &versions, "")?;
    remove_others(&folder(data), &saved, BEFORE)
}
/// Remove the entries of `directory` that begin with `prefix` and are not in `kept`.
fn remove_others(directory: &Path, kept: &[String], prefix: &str) -> Result<()> {
    let entries = match std::fs::read_dir(directory) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(prefix) && !kept.iter().any(|kept| *kept == name) {
            remove(&entry.path())?;
        }
    }
    Ok(())
}

/// Keep the database and the configuration as they are, for a return from `release`. The
/// database is copied through SQLite, with what its log holds.
pub fn save(data: &Path, configuration: &Path, release: &Release) -> Result<()> {
    let directory = before(data, release)?;
    remove(&directory)?;
    std::fs::create_dir_all(folder(data))?;
    crate::catalog_package::private_directory(&directory)?;
    let database = directory.join(DATABASE);
    // SQLite creates the copy with the umask; the directory is private whatever that is.
    rusqlite::Connection::open(data.join(DATABASE))?
        .execute("VACUUM INTO ?1", [database.to_string_lossy()])?;
    std::fs::File::options()
        .write(true)
        .open(&database)?
        .sync_all()?;
    let text = crate::file_input::read(configuration, crate::configuration::SOURCE_BYTES, false)?;
    let mut copy = crate::catalog_package::create(&directory.join(CONFIGURATION))?;
    std::io::Write::write_all(&mut copy, &text)?;
    copy.sync_all()?;
    sync(&directory)
}

#[derive(Debug, Serialize)]
pub struct Returned {
    pub version: String,
    /// Whether the database and the configuration from before the update were put back.
    pub data_restored: bool,
}
/// Return to the version before the last update, with the daemon stopped. What the gateway
/// stored since is kept when that version can use it; else the database and the configuration
/// saved before the update are put back.
pub fn rollback(configuration: &Path) -> Result<Returned> {
    let data = super::launch::settings(configuration)?.data_dir;
    let _lock = crate::data_directory::lock(&data)?;
    let record = read(&data)?;
    let (installed, previous) = record
        .installed
        .as_ref()
        .zip(record.previous.as_ref())
        .context("no earlier version is kept")?;
    let schema = schema(&data)?;
    let data_restored = schema.is_some_and(|schema| schema > previous.storage_schema)
        || !accepts(&data, previous, configuration)?;
    if data_restored {
        let saved = before(&data, installed)?;
        // Until the record is written, the command can be given again and does the same.
        restore_configuration(&saved.join(CONFIGURATION), configuration)?;
        restore_database(&saved.join(DATABASE), &data)?;
        crate::fault::point("update.returned");
    }
    let returned = Returned {
        version: previous.version.clone(),
        data_restored,
    };
    let record = Record {
        installed: previous.release.clone(),
        previous: None,
        last: None,
        ..record.clone()
    };
    write(&data, &record)?;
    sweep(&data, &record)?;
    Ok(returned)
}
fn schema(data: &Path) -> Result<Option<i64>> {
    let path = data.join(DATABASE);
    if !path.try_exists()? {
        return Ok(None);
    }
    let database =
        rusqlite::Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    Ok(Some(database.pragma_query_value(
        None,
        "user_version",
        |row| row.get(0),
    )?))
}
/// Whether the version before accepts the configuration as it is now.
fn accepts(data: &Path, previous: &Previous, configuration: &Path) -> Result<bool> {
    let Some(release) = &previous.release else {
        // The program the machine starts is the one this command runs in.
        return Ok(crate::config::Config::load(configuration).is_ok());
    };
    let mut command = std::process::Command::new(version_folder(data, release)?.join(PROGRAM));
    command
        .args(["validate", "--config"])
        .arg(configuration)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null());
    // The service account owns that program, so root does not run it as root.
    #[cfg(unix)]
    if unsafe { libc::geteuid() } == 0 {
        use std::os::unix::{fs::MetadataExt, process::CommandExt};
        let owner = std::fs::metadata(data)?;
        command.uid(owner.uid()).gid(owner.gid());
    }
    Ok(command
        .status()
        .with_context(|| format!("version {} cannot be started", previous.version))?
        .success())
}
/// Write the saved text into the configuration file, which keeps its owner and mode.
fn restore_configuration(saved: &Path, configuration: &Path) -> Result<()> {
    let text = crate::file_input::read(saved, crate::configuration::SOURCE_BYTES, false)?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options
        .open(configuration)
        .with_context(|| format!("cannot write {}", configuration.display()))?;
    std::io::Write::write_all(&mut file, &text)?;
    file.sync_all()?;
    Ok(())
}
/// Replace the database with a saved one. A root command works in a directory the service
/// account owns: the copy never follows a link planted there and belongs to that account.
fn restore_database(saved: &Path, data: &Path) -> Result<()> {
    let staged = data.join(format!("{DATABASE}.rollback"));
    remove(&staged)?;
    let mut source = crate::file_input::open(saved, u64::MAX, false)
        .with_context(|| format!("cannot open the saved database {}", saved.display()))?;
    let mut copy = crate::catalog_package::create(&staged)?;
    #[cfg(unix)]
    crate::data_directory::give_to_owner(&copy, data)?;
    std::io::copy(&mut source, &mut copy)?;
    copy.sync_all()?;
    drop(copy);
    for suffix in ["-wal", "-shm"] {
        remove(&data.join(format!("{DATABASE}{suffix}")))?;
    }
    std::fs::rename(&staged, data.join(DATABASE))?;
    sync(data)
}

#[cfg(test)]
#[path = "record_tests.rs"]
mod tests;
