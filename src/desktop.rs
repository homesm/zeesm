//! Windows desktop start: `zeesm.exe` started without arguments (a double-click) serves the
//! web UI built into it.
//!
//! The first start writes `%LOCALAPPDATA%\zeesm\zeesm.toml` (web UI on, loopback port 8091,
//! data in `data` beside it); an existing file is used as it is. The web UI travels inside the
//! program as one archive, unpacked to `ui` beside the configuration only when the installed
//! copy came from another build, and verified like any UI package before it replaces that copy.
//! The browser opens on the UI once the API is ready. When an update is installed, this
//! program starts that version and waits for it (`update::launch`).
use anyhow::{Context, Result, bail, ensure};
use std::{
    ffi::OsString,
    io::Read,
    net::SocketAddr,
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

static ARCHIVE: &[u8] = include_bytes!(env!("ZEESM_UI_ARCHIVE"));
const ARCHIVE_SHA256: &str = env!("ZEESM_UI_ARCHIVE_SHA256");
const LISTEN: &str = "127.0.0.1:8091";
const MEMBERS: usize = 512;
const MEMBER_BYTES: u64 = 4 * 1024 * 1024;
static DESKTOP: AtomicBool = AtomicBool::new(false);

/// How this process was started.
pub enum Start {
    /// With a command line: parse it as usual.
    Command,
    /// From the desktop: serve with these arguments.
    Serve(Vec<OsString>),
    /// From the desktop while another start already serves the folder; nothing to do.
    Done,
}

pub fn start() -> Result<Start> {
    if std::env::args_os().len() != 1 {
        return Ok(Start::Command);
    }
    DESKTOP.store(true, Ordering::Relaxed);
    let base = PathBuf::from(std::env::var_os("LOCALAPPDATA").context("LOCALAPPDATA is not set")?)
        .join("zeesm");
    std::fs::create_dir_all(&base)?;
    let path = base.join("zeesm.toml");
    if !path.exists() {
        let text = |path: PathBuf| toml::Value::String(path.display().to_string()).to_string();
        std::fs::write(
            &path,
            format!(
                "# Written by zeesm.exe on its first start. Edit it while zeesm is stopped.\n\
                 schema_version = 1\ndata_dir = {}\n\n[api]\nlisten = \"{LISTEN}\"\n\n\
                 [ui]\nenabled = true\nassets_dir = {}\n",
                text(base.join("data")),
                text(base.join("ui")),
            ),
        )
        .context("cannot write the first configuration")?;
    }
    // Not read as a whole: an updated version may have written settings this one does not know.
    let config = crate::update::launch::settings(&path)?;
    let listen = config.api.listen.unwrap_or(LISTEN.parse()?);
    let url = format!("http://{}/", browsable(listen));
    std::fs::create_dir_all(&config.data_dir)?;
    // A second double-click finds the data folder locked: show the running gateway instead.
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(config.data_dir.join("daemon.lock"))?;
    if fs2::FileExt::try_lock_exclusive(&lock).is_err() {
        println!("zeesm is already running; opening {url}");
        open(&url);
        return Ok(Start::Done);
    }
    drop(lock);
    install_ui(&base)?;
    let ready = base.join("zeesm.ready");
    let _ = std::fs::remove_file(&ready);
    println!(
        "zeesm is starting.\nThe web UI opens in your browser at {url}\n\
         Settings and data: {}\nKeep this window open while you use zeesm; close it or press Ctrl+C to stop.\n",
        base.display()
    );
    if browser() {
        let watched = ready.clone();
        std::thread::spawn(move || {
            let until = Instant::now() + Duration::from_secs(120);
            while Instant::now() < until {
                if let Ok(address) = std::fs::read_to_string(&watched)
                    && let Ok(address) = address.trim().parse::<SocketAddr>()
                {
                    open(&format!("http://{}/", browsable(address)));
                    return;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        });
    }
    Ok(Start::Serve(vec![
        "zeesm".into(),
        "serve".into(),
        "--config".into(),
        path.into(),
        "--ready-file".into(),
        ready.into(),
    ]))
}

/// Keep a desktop start's window open so its reason for stopping can be read.
pub fn stopped(error: &anyhow::Error) {
    if DESKTOP.load(Ordering::Relaxed) {
        eprintln!("\nzeesm stopped: {error:#}");
        hold_window();
    }
}
/// The reason is on the screen already: wait until it was read.
pub(crate) fn hold_window() {
    if DESKTOP.load(Ordering::Relaxed) {
        eprintln!("Press Enter to close this window.");
        let _ = std::io::stdin().read_line(&mut String::new());
    }
}

/// A wildcard listener is reached on loopback.
fn browsable(mut address: SocketAddr) -> SocketAddr {
    if address.ip().is_unspecified() {
        address.set_ip(std::net::Ipv4Addr::LOCALHOST.into());
    }
    address
}

/// `ZEESM_OPEN_BROWSER=0` keeps the browser closed (tests, or a PC without one).
fn browser() -> bool {
    std::env::var_os("ZEESM_OPEN_BROWSER").is_none_or(|v| v != "0")
}

fn open(url: &str) {
    if !browser() {
        return;
    }
    if let Err(error) = launch(url) {
        eprintln!("Open {url} in a browser to use zeesm ({error:#}).");
    }
}

/// Open `url` in the default browser from a short-lived `rundll32` process. The shell and COM
/// libraries that opening a URL loads then stay out of the gateway, which would otherwise keep
/// them in memory until it stops.
fn launch(url: &str) -> Result<()> {
    use std::process::{Command, Stdio};
    // The system directory's own copy, not one beside zeesm.exe or on the search path.
    let program = system_directory()?.join("rundll32.exe");
    let status = Command::new(&program)
        .args(["url.dll,FileProtocolHandler", url])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .with_context(|| format!("cannot start {}", program.display()))?;
    ensure!(
        status.success(),
        "{} ended with {status}",
        program.display()
    );
    Ok(())
}

fn system_directory() -> Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
    // Windows lives in a folder whose path fits MAX_PATH (260 characters).
    let mut buffer = [0u16; 260];
    // SAFETY: `buffer` is writable for its full length.
    let length = unsafe { GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32) } as usize;
    // 0 is a failure; a length beyond the buffer is the size the path would need.
    ensure!(
        length != 0 && length < buffer.len(),
        "cannot find the Windows system directory: {}",
        std::io::Error::last_os_error()
    );
    Ok(OsString::from_wide(&buffer[..length]).into())
}

/// Unpack the built-in UI when the installed copy came from another build.
pub(crate) fn install_ui(base: &Path) -> Result<()> {
    let target = base.join("ui");
    let marker = base.join("ui.sha256");
    if target.join("zeesm-ui.json").is_file()
        && std::fs::read_to_string(&marker).is_ok_and(|v| v.trim() == ARCHIVE_SHA256)
    {
        return Ok(());
    }
    let staging = base.join("ui.new");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir(&staging)?;
    let mut archive = tar::Archive::new(zstd::stream::read::Decoder::with_buffer(ARCHIVE)?);
    let mut members = 0;
    for entry in archive.entries()? {
        let mut entry = entry?;
        members += 1;
        let path = entry.path()?.into_owned();
        ensure!(
            members <= MEMBERS
                && path.as_os_str().len() <= 256
                && path.components().all(|c| matches!(c, Component::Normal(_))),
            "invalid built-in UI member"
        );
        let destination = staging.join(&path);
        match entry.header().entry_type() {
            tar::EntryType::Directory => std::fs::create_dir_all(&destination)?,
            tar::EntryType::Regular => {
                ensure!(entry.size() <= MEMBER_BYTES, "built-in UI member too large");
                if let Some(parent) = destination.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mut file = std::fs::File::create(&destination)?;
                std::io::copy(&mut (&mut entry).take(MEMBER_BYTES), &mut file)?;
            }
            _ => bail!("invalid built-in UI member"),
        }
    }
    // Verify it like any UI package before it replaces the installed copy.
    crate::ui_assets::Package::load(&staging).context("built-in web UI")?;
    let previous = base.join("ui.old");
    let _ = std::fs::remove_dir_all(&previous);
    if target.exists() {
        std::fs::rename(&target, &previous)?;
    }
    std::fs::rename(&staging, &target)?;
    let _ = std::fs::remove_dir_all(&previous);
    std::fs::write(&marker, ARCHIVE_SHA256)?;
    Ok(())
}
