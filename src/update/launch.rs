//! Which program runs: the one the machine starts, or the version an update installed.
//!
//! The program a person installed (the archive's, the package's, the image's) is never
//! written. At each start it reads the record first and, when that names a newer version, gives
//! way to it: on Unix the same process goes on as that program, so a service manager or a
//! container sees no end; on Windows it starts that program and waits for it.
use super::record::{self, PROGRAM, Release};
use anyhow::{Context, Result};
use serde::Deserialize;
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    process::Command,
};

/// Set for a version in the data directory: the program the machine started.
const ENTRY: &str = "ZEESM_ENTRY";
/// Set with it: how that program was installed.
const INSTALLED_AS: &str = "ZEESM_INSTALLED_AS";
/// The file that says how a program was installed, beside it or in the Debian package's data.
const MARKERS: [&str; 2] = ["installed-as", "../share/zeesm/installed-as"];
/// The exit code with which an updated version asks the program that started it to start again.
#[cfg(windows)]
const AGAIN: i32 = 75;

/// How the program the machine starts was installed, which decides whether it updates itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstalledAs {
    Archive,
    Debian,
    Image,
    Smhub,
    /// The Windows program.
    Windows,
    /// A program without a marker: a developer's build, or one copied by hand.
    Unknown,
}
impl InstalledAs {
    const ALL: [(Self, &str); 6] = [
        (Self::Archive, "archive"),
        (Self::Debian, "debian"),
        (Self::Image, "image"),
        (Self::Smhub, "smhub"),
        (Self::Windows, "windows"),
        (Self::Unknown, "unknown"),
    ];
    fn from_word(word: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|(_, name)| *name == word.trim())
            .map_or(Self::Unknown, |(kind, _)| kind)
    }
    pub fn as_str(self) -> &'static str {
        Self::ALL
            .into_iter()
            .find(|(kind, _)| *kind == self)
            .map_or("unknown", |(_, name)| name)
    }
    pub fn installs_itself(self) -> bool {
        self != Self::Unknown
    }
    fn of(program: &Path) -> Result<Self> {
        if cfg!(all(windows, feature = "desktop")) {
            return Ok(Self::Windows);
        }
        let directory = program.parent().context("a program without a directory")?;
        for marker in MARKERS.map(|marker| directory.join(marker)) {
            if marker.is_file() {
                let word = crate::file_input::read(&marker, 64, false)?;
                return Ok(Self::from_word(&String::from_utf8_lossy(&word)));
            }
        }
        Ok(Self::Unknown)
    }
}

/// The settings the program the machine starts needs before it gives way. It may be older than
/// the version that wrote the file, so what it does not know is passed over.
#[derive(Deserialize)]
pub struct Settings {
    pub data_dir: PathBuf,
    #[serde(default)]
    pub api: Api,
}
#[derive(Default, Deserialize)]
pub struct Api {
    pub listen: Option<std::net::SocketAddr>,
}
pub fn settings(configuration: &Path) -> Result<Settings> {
    let text = crate::file_input::read(configuration, crate::configuration::SOURCE_BYTES, false)
        .with_context(|| format!("cannot read {}", configuration.display()))?;
    toml::from_slice(&text).with_context(|| {
        format!(
            "{} does not say where the data directory is",
            configuration.display()
        )
    })
}

/// How this process was started.
#[derive(Clone, Debug)]
pub struct Launch {
    /// The program the machine starts.
    entry: PathBuf,
    /// Its arguments, which the version that runs gets as they came.
    arguments: Vec<OsString>,
    /// Whether this process is a version in the data directory.
    updated: bool,
    installed_as: InstalledAs,
}
impl Launch {
    /// `arguments` are the command line's, without the program's name.
    pub fn new(arguments: &[OsString]) -> Result<Self> {
        let program = std::env::current_exe().context("cannot find this program's file")?;
        let entry = std::env::var_os(ENTRY).map(PathBuf::from);
        let updated = entry.is_some();
        let installed_as = if updated {
            InstalledAs::from_word(&std::env::var(INSTALLED_AS).unwrap_or_default())
        } else {
            InstalledAs::of(&program)?
        };
        if updated {
            let folder = Path::new(PROGRAM)
                .components()
                .try_fold(program.as_path(), |path, _| path.parent())
                .context("an updated version outside its directory")?;
            // An updated version on Windows carries its web UI inside.
            #[cfg(all(windows, feature = "desktop"))]
            crate::desktop::install_ui(folder)?;
            #[cfg(feature = "ui")]
            crate::ui_assets::serve_from(folder.join("ui"));
            #[cfg(windows)]
            end_with_the_entry();
        }
        Ok(Self {
            entry: entry.unwrap_or(program),
            arguments: arguments.to_vec(),
            updated,
            installed_as,
        })
    }
    pub fn installed_as(&self) -> InstalledAs {
        self.installed_as
    }
    /// Run the version an update installed in place of this program, if there is a newer one.
    /// It returns when this program is the one that runs.
    pub fn give_way(&self, configuration: &Path) -> Result<()> {
        if self.updated || !self.installed_as.installs_itself() {
            return Ok(());
        }
        loop {
            let data = settings(configuration)?.data_dir;
            let Some(release) = record::newer(&data)? else {
                return Ok(());
            };
            let program = record::version_folder(&data, &release)?.join(PROGRAM);
            tracing::info!(version = %release.version, "starting the updated version");
            let mut command = Command::new(program);
            command
                .args(&self.arguments)
                .env(ENTRY, &self.entry)
                .env(INSTALLED_AS, self.installed_as.as_str());
            self.run(command, &data, &release)?;
        }
    }
    /// Become the version; it comes back only when the machine cannot start its program.
    #[cfg(unix)]
    fn run(&self, mut command: Command, data: &Path, release: &Release) -> Result<()> {
        use std::os::unix::process::CommandExt;
        record::not_started(data, release, &command.exec())
    }
    /// Start the version and end as it ends; it comes back when the version asks to be started
    /// again or cannot be started.
    #[cfg(windows)]
    fn run(&self, command: Command, data: &Path, release: &Release) -> Result<()> {
        use tokio::signal::windows;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(async {
            // Ctrl+C and closing the window reach both programs: the version stops in order,
            // and this program, which would end at once without these, waits for it.
            let _heard = (
                windows::ctrl_c()?,
                windows::ctrl_break()?,
                windows::ctrl_close()?,
                windows::ctrl_logoff()?,
                windows::ctrl_shutdown()?,
            );
            let mut command = tokio::process::Command::from(command);
            let mut child = match command.stdin(std::process::Stdio::piped()).spawn() {
                Ok(child) => child,
                Err(error) => return record::not_started(data, release, &error),
            };
            // Held open for as long as this program runs (`end_with_the_entry`).
            let _held = child.stdin.take();
            let status = child.wait().await?;
            if status.code() == Some(AGAIN) {
                return Ok(());
            }
            #[cfg(feature = "desktop")]
            if !status.success() {
                crate::desktop::hold_window();
            }
            std::process::exit(status.code().unwrap_or(1));
        })
    }
    /// An update is installed and this daemon has stopped: start the program the machine
    /// starts again, which chooses the version. It returns when this program is to run on.
    pub fn restart(&self, configuration: &Path) -> Result<()> {
        if !self.updated {
            return self.give_way(configuration);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            let error = Command::new(&self.entry)
                .args(&self.arguments)
                .env_remove(ENTRY)
                .env_remove(INSTALLED_AS)
                .exec();
            Err(error).with_context(|| format!("cannot start {} again", self.entry.display()))
        }
        #[cfg(windows)]
        std::process::exit(AGAIN);
    }
}
/// The entry program holds this process's standard input open: when it closes, somebody ended
/// that program alone, and this one ends with it.
#[cfg(windows)]
fn end_with_the_entry() {
    std::thread::spawn(|| {
        let _ = std::io::copy(&mut std::io::stdin(), &mut std::io::sink());
        std::process::exit(1);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_marker_says_how_a_program_was_installed() {
        let directory = tempfile::tempdir().unwrap();
        let bin = directory.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let program = bin.join("zeesm");
        let of = || InstalledAs::of(&program).unwrap();
        assert_eq!(of(), InstalledAs::Unknown);
        assert!(!of().installs_itself());
        // The Debian package has no directory of its own for the program.
        std::fs::create_dir_all(directory.path().join("share/zeesm")).unwrap();
        std::fs::write(
            directory.path().join("share/zeesm/installed-as"),
            "debian\n",
        )
        .unwrap();
        assert_eq!(of(), InstalledAs::Debian);
        std::fs::write(bin.join("installed-as"), "archive\n").unwrap();
        assert_eq!(of(), InstalledAs::Archive);
        assert!(of().installs_itself());
        std::fs::write(bin.join("installed-as"), "something new\n").unwrap();
        assert_eq!(of(), InstalledAs::Unknown);
        for (kind, word) in InstalledAs::ALL {
            assert_eq!((kind.as_str(), InstalledAs::from_word(word)), (word, kind));
        }
    }

    #[test]
    fn the_data_directory_is_read_from_a_configuration_this_version_does_not_know() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("zeesm.toml");
        std::fs::write(
            &path,
            "schema_version = 9\ndata_dir = \"/srv/zeesm\"\n[something_new]\nlevel = 3\n",
        )
        .unwrap();
        assert!(crate::config::Config::load(&path).is_err());
        assert_eq!(
            settings(&path).unwrap().data_dir,
            PathBuf::from("/srv/zeesm")
        );
    }
}
