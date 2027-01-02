//! Fixture ports. A fixture process started with [`listen`] binds a port the kernel picks and
//! reports it, so no other process can take the port between selection and bind. The daemon's
//! API keeps an explicit port from [`allocate`], because configuration activation rebinds it
//! and tests rely on the same address across restarts; [`daemon`] starts it, names any
//! failure, and reports an API bind that found the port taken so a first start can move on.
#![allow(dead_code)]
use std::io::{BufRead, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Reserve a distinct port number within a test binary, below Linux's usual ephemeral client
/// range. The port is free when chosen, but another process can still take it before the
/// caller binds it: prefer [`listen`] where the process can report its own port.
pub fn allocate() -> u16 {
    static USED: std::sync::OnceLock<std::sync::Mutex<std::collections::BTreeSet<u16>>> =
        std::sync::OnceLock::new();
    let mut used = USED.get_or_init(Default::default).lock().unwrap();
    let start = rand::random::<u16>() % 12000;
    for offset in 0..12000 {
        let port = 20000 + (start + offset) % 12000;
        if !used.contains(&port) && std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            used.insert(port);
            return port;
        }
    }
    panic!("no local fixture ports available")
}

/// Wait for a ready file holding a socket address; `None` when the process exited first.
async fn ready(child: &mut Child, path: &Path, name: &str, wanted: &str) -> Option<SocketAddr> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(address) = std::fs::read_to_string(path)
            .ok()
            .and_then(|text| text.trim().parse::<SocketAddr>().ok())
        {
            return Some(address);
        }
        if child.try_wait().unwrap().is_some() {
            return None;
        }
        assert!(
            Instant::now() < deadline,
            "{name} did not report listening on {wanted} within 60 s"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Start a fixture process listening at `address`, a loopback address and port a test needs
/// (such as a network coordinator's own port on an address of its own), once it reported
/// listening in its `--ready-file`.
pub async fn listen_at(command: &mut Command, name: &str, address: &str) -> Child {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("ready");
    let mut child = command
        .args(["--listen", address, "--ready-file"])
        .arg(&path)
        .spawn()
        .unwrap_or_else(|error| panic!("{name} could not start: {error}"));
    match ready(&mut child, &path, name, address).await {
        Some(_) => child,
        None => panic!(
            "{name} exited with {} before listening",
            child.wait().unwrap()
        ),
    }
}

/// Start a fixture process on a port the kernel picks (`--listen 127.0.0.1:0`) and return it
/// with the port it reported in its `--ready-file`.
pub async fn listen(command: &mut Command, name: &str) -> (Child, u16) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("ready");
    let mut child = command
        .args(["--listen", "127.0.0.1:0", "--ready-file"])
        .arg(&path)
        .spawn()
        .unwrap_or_else(|error| panic!("{name} could not start: {error}"));
    match ready(&mut child, &path, name, "127.0.0.1:0").await {
        Some(address) => (child, address.port()),
        None => panic!(
            "{name} exited with {} before listening",
            child.wait().unwrap()
        ),
    }
}

/// How a daemon start ended.
pub enum Start {
    /// The API is ready on this address.
    Ready(SocketAddr),
    /// The daemon exited before its API was ready because the API port was taken.
    PortTaken(String),
    /// The daemon exited before its API was ready for another reason.
    Exited(String),
}

/// Start `zeesm serve` (`command` without `--ready-file` or a standard error setting) and wait
/// until its API is ready. Standard error goes to `log` when given, otherwise to the test's
/// own standard error, and is watched for an API bind that found its port in use.
pub async fn daemon(
    command: &mut Command,
    ready_file: &Path,
    log: Option<&Path>,
) -> (Child, Start) {
    let _ = std::fs::remove_file(ready_file);
    let mut child = command
        .arg("--ready-file")
        .arg(ready_file)
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| panic!("daemon could not start: {error}"));
    let taken = Arc::new(AtomicBool::new(false));
    let output = child.stderr.take().unwrap();
    let mut target: Box<dyn Write + Send> = match log {
        Some(path) => Box::new(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .unwrap(),
        ),
        None => Box::new(std::io::stderr()),
    };
    let watch = taken.clone();
    let forwarding = std::thread::spawn(move || {
        for line in std::io::BufReader::new(output)
            .lines()
            .map_while(Result::ok)
        {
            if line.contains("Address already in use") || line.contains("os error 98") {
                watch.store(true, Ordering::Relaxed);
            }
            let _ = writeln!(target, "{line}");
        }
    });
    match ready(&mut child, ready_file, "daemon", "its API port").await {
        Some(address) => (child, Start::Ready(address)),
        None => {
            let status = child.wait().unwrap();
            // The process is gone, so its standard error ends; read it to the end first.
            let _ = forwarding.join();
            let reason = format!("daemon exited with {status} before its API was ready");
            if taken.load(Ordering::Relaxed) {
                (child, Start::PortTaken(reason))
            } else {
                (child, Start::Exited(reason))
            }
        }
    }
}

/// The ready file a World's daemon writes, inside the World's directory.
pub fn ready_file(directory: &Path) -> PathBuf {
    directory.join("daemon.ready")
}

/// Start a test World's daemon with `zeesm serve --config <config>` and wait until its API is
/// ready. `url` holds the API address; only the first start (`started` false) may move it to a
/// fresh port when the chosen one was taken, rewriting the configuration's `listen` line.
pub async fn world_daemon(
    config: &Path,
    directory: &Path,
    url: &mut String,
    started: &mut bool,
    log: Option<&Path>,
) -> Child {
    world_daemon_with(config, directory, url, started, log, &[]).await
}

/// [`world_daemon`] with environment variables set for the daemon.
pub async fn world_daemon_with(
    config: &Path,
    directory: &Path,
    url: &mut String,
    started: &mut bool,
    log: Option<&Path>,
    environment: &[(&str, &str)],
) -> Child {
    let port: u16 = url.rsplit(':').next().unwrap().parse().unwrap();
    let mut moved = None;
    let child = start_daemon(
        || {
            let mut command = Command::new(env!("CARGO_BIN_EXE_zeesm"));
            command
                .args(["serve", "--config"])
                .arg(config)
                .envs(environment.iter().copied())
                .stdout(Stdio::null());
            command
        },
        directory,
        log,
        port,
        !*started,
        |old, new| {
            let text = std::fs::read_to_string(config).unwrap();
            std::fs::write(
                config,
                text.replace(
                    &format!("listen=\"127.0.0.1:{old}\""),
                    &format!("listen=\"127.0.0.1:{new}\""),
                ),
            )
            .unwrap();
            moved = Some(new);
        },
    )
    .await;
    if let Some(new) = moved {
        *url = format!("http://127.0.0.1:{new}");
    }
    *started = true;
    child
}

/// Start a World's daemon on `port`. A first start whose API bind found the port taken moves
/// to a fresh port once and says so; `relisten(old, new)` updates the configuration and the
/// World's address. Any other early exit is a named failure.
pub async fn start_daemon(
    command: impl Fn() -> Command,
    directory: &Path,
    log: Option<&Path>,
    port: u16,
    first: bool,
    mut relisten: impl FnMut(u16, u16),
) -> Child {
    let mut port = port;
    let mut retried = false;
    loop {
        let (child, start) = daemon(&mut command(), &ready_file(directory), log).await;
        match start {
            Start::Ready(_) => return child,
            Start::PortTaken(reason) if first && !retried => {
                let fresh = allocate();
                // Written past the test harness's output capture, so it shows on success too.
                let _ = writeln!(
                    std::io::stderr(),
                    "{reason}: API port {port} was already in use; retrying once on port {fresh}"
                );
                relisten(port, fresh);
                port = fresh;
                retried = true;
            }
            Start::PortTaken(reason) => {
                panic!("{reason}: API port {port} was already in use")
            }
            Start::Exited(reason) => panic!("{reason} on port {port}"),
        }
    }
}
