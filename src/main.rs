use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use zeesm::{app::App, config::Config};

/// Counts what allocations hold, for the runtime summary's data figures.
#[global_allocator]
static ALLOCATOR: zeesm::heap::Counting = zeesm::heap::Counting;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    /// Generate backup recipients or verify an encrypted archive locally.
    Backup {
        #[command(subcommand)]
        action: BackupCommand,
    },
    /// Go back after an update.
    #[cfg(feature = "self-update")]
    Release {
        #[command(subcommand)]
        action: ReleaseCommand,
    },
    /// Manage scoped credentials using local Unix administrator authority.
    #[cfg(unix)]
    Admin {
        #[arg(long, default_value = "/run/zeesm/api.sock")]
        socket: PathBuf,
        #[command(subcommand)]
        action: CredentialCommand,
    },
    Serve {
        #[arg(short, long, default_value = "config.toml")]
        config: PathBuf,
        /// Write the API's bound address to this file each time the API is ready, replacing
        /// it atomically: a test and provisioning aid for knowing when and where to connect.
        #[arg(long)]
        ready_file: Option<PathBuf>,
        #[cfg(feature = "self-update")]
        #[command(flatten)]
        updates: Updates,
    },
    Validate {
        #[arg(short, long, default_value = "config.toml")]
        config: PathBuf,
    },
    CatalogCompile {
        #[arg(long)]
        source: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
    /// Check a catalog package against a package list and unpack it into a new directory;
    /// does not install it in a gateway.
    CatalogVerify {
        /// The package list (HTTPS, or HTTP on a literal loopback address).
        #[arg(long)]
        list_url: String,
        /// The package's name in the list.
        #[arg(long)]
        target: String,
        #[arg(long)]
        package: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
    #[cfg(feature = "mcp")]
    Mcp {
        #[arg(long, required = true)]
        stdio: bool,
        /// HTTP(S) API origin; defaults to http://127.0.0.1:8787.
        #[arg(long, conflicts_with = "unix_socket")]
        api: Option<String>,
        /// Local API socket; authentication uses the daemon's Unix peer UID mapping.
        #[arg(long, conflicts_with_all = ["api", "token_file"])]
        unix_socket: Option<PathBuf>,
        #[arg(long, required_unless_present = "unix_socket")]
        token_file: Option<PathBuf>,
        #[arg(long)]
        allow_control: bool,
    },
}
#[cfg(feature = "self-update")]
#[derive(Subcommand)]
enum ReleaseCommand {
    /// Return to the version before the last update, with zeesm stopped. The database and the
    /// configuration are kept when that version can use them; otherwise those saved before
    /// the update are put back.
    Rollback {
        #[cfg_attr(unix, arg(long, default_value = "/etc/zeesm/zeesm.toml"))]
        #[cfg_attr(not(unix), arg(long))]
        config: PathBuf,
    },
}
#[cfg(feature = "self-update")]
#[derive(clap::Args)]
struct Updates {
    /// Where the files of the update channels are (HTTPS); empty to look for no updates.
    #[arg(long, env = "ZEESM_UPDATES", default_value = zeesm::update::UPDATES, value_parser = zeesm::update::address)]
    updates: String,
    /// Root certificates (PEM) trusted for updates besides the built-in ones.
    #[arg(long, env = "ZEESM_EXTRA_ROOTS")]
    extra_roots: Option<PathBuf>,
}
#[derive(Subcommand)]
enum BackupCommand {
    /// Restore an encrypted gateway archive into this stopped gateway's storage.
    Restore {
        #[arg(long)]
        archive: PathBuf,
        #[arg(long)]
        identity_file: PathBuf,
        #[arg(long, default_value = "/etc/zeesm/zeesm.toml")]
        config: PathBuf,
        /// Confirm the source coordinator is retired and will not transmit again;
        /// required before the checkpoint may restore a replacement radio.
        #[arg(long)]
        source_retired: bool,
    },
    /// Save a new private age identity; print only its public recipient.
    Keygen {
        #[arg(long)]
        output: PathBuf,
    },
    /// Verify archive and cross-member records without authorizing restoration.
    Validate {
        #[arg(long)]
        archive: PathBuf,
        #[arg(long)]
        identity_file: PathBuf,
    },
    /// Verify encryption and all member hashes; print manifest metadata only.
    Inspect {
        #[arg(long)]
        archive: PathBuf,
        #[arg(long)]
        identity_file: PathBuf,
    },
}
#[cfg(unix)]
#[derive(Subcommand)]
enum CredentialCommand {
    /// Create or recover the administrator token; the output file must not exist.
    Bootstrap {
        #[arg(long)]
        expected_revision: Option<String>,
        #[arg(long)]
        output_token: PathBuf,
    },
    List,
    /// Print a one-time web UI setup code (valid 30 minutes) to choose a new administrator password.
    SetupCode,
    /// Read grants from a JSON document and save the generated secret privately.
    Issue {
        #[arg(long)]
        request: PathBuf,
        #[arg(long)]
        output_token: PathBuf,
    },
    Rotate {
        principal: String,
        #[arg(long)]
        expected_revision: String,
        #[arg(long, conflicts_with = "clear_expiry")]
        expires_at: Option<String>,
        #[arg(long)]
        clear_expiry: bool,
        #[arg(long)]
        output_token: PathBuf,
    },
}
fn main() -> Result<()> {
    cli().inspect_err(|_error| {
        // A double-clicked Windows start keeps its window open to show why zeesm stopped.
        #[cfg(all(windows, feature = "desktop"))]
        zeesm::desktop::stopped(_error);
    })
}
fn cli() -> Result<()> {
    // Before any command opens a database.
    zeesm::heap::count_program()?;
    // The HomeSM module role reads HomeSM's module arguments, not zeesm's.
    let arguments: Vec<String> = std::env::args().collect();
    if arguments.get(1).map(String::as_str) == Some("module") {
        return module(&arguments[2..]);
    }
    {
        use tracing_subscriber::{Layer, layer::SubscriberExt, util::SubscriberInitExt};
        let default = tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| "zeesm=info".into());
        if let Some(level) = default.max_level_hint() {
            zeesm::logging::set_daemon_level(level);
        }
        // One filter decides each event once; standard error and the recent-line ring
        // (the logs API) receive the same events.
        tracing_subscriber::registry()
            .with(
                tracing_subscriber::fmt::layer()
                    .with_writer(std::io::stderr)
                    .and_then(zeesm::logging::Recent)
                    .with_filter(zeesm::logging::NetworkFilter { default }),
            )
            .init();
    }
    let arguments: Vec<std::ffi::OsString> = std::env::args_os().collect();
    #[cfg(all(windows, feature = "desktop"))]
    let arguments = match zeesm::desktop::start()? {
        zeesm::desktop::Start::Command => arguments,
        zeesm::desktop::Start::Serve(arguments) => arguments,
        zeesm::desktop::Start::Done => return Ok(()),
    };
    let cli = Cli::parse_from(&arguments);
    let (path, start) = match cli.command {
        #[cfg(feature = "self-update")]
        Command::Release {
            action: ReleaseCommand::Rollback { config },
        } => {
            let returned = zeesm::update::record::rollback(&config)?;
            println!("{}", serde_json::to_string_pretty(&returned)?);
            return Ok(());
        }
        Command::Backup { action } => {
            match action {
                BackupCommand::Restore {
                    archive,
                    identity_file,
                    config,
                    source_retired,
                } => {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .max_blocking_threads(1)
                        .enable_all()
                        .build()?;
                    let report = runtime.block_on(zeesm::backup_restore::restore(
                        zeesm::backup_restore::Options {
                            archive: &archive,
                            identity: &identity_file,
                            config: &config,
                            source_retired,
                        },
                    ))?;
                    println!("{}", serde_json::to_string_pretty(&report)?);
                }
                BackupCommand::Keygen { output } => {
                    println!("{}", zeesm::backup_archive::keygen(&output)?)
                }
                BackupCommand::Validate {
                    archive,
                    identity_file,
                } => {
                    let bundle = zeesm::backup_bundle::validate_file(&archive, &identity_file)?;
                    println!("{}", serde_json::to_string_pretty(&bundle.report())?);
                }
                BackupCommand::Inspect {
                    archive,
                    identity_file,
                } => {
                    let manifest = zeesm::backup_archive::inspect(&archive, &identity_file)
                        .map_err(|_|anyhow::anyhow!("backup verification failed: invalid envelope, identity, integrity or file permissions"))?;
                    println!("{}", serde_json::to_string_pretty(&manifest)?);
                }
            }
            return Ok(());
        }
        #[cfg(unix)]
        Command::Admin { socket, action } => {
            let value=tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
                match action {
                    CredentialCommand::List=>zeesm::local_admin::request(&socket,hyper::Method::GET,"/api/v1/credentials",None).await,
                    CredentialCommand::SetupCode=>zeesm::local_admin::request(&socket,hyper::Method::POST,"/api/v1/credentials/setup-code",None).await,
                    CredentialCommand::Bootstrap{expected_revision,output_token}=>{
                        let revision=match expected_revision {Some(revision)=>revision,None=>zeesm::local_admin::request(&socket,hyper::Method::GET,"/api/v1/credentials/bootstrap",None).await?["revision"].as_str().context("bootstrap revision missing")?.to_owned()};
                        zeesm::local_admin::credential(&socket,"/api/v1/credentials/bootstrap",serde_json::json!({"expected_revision":revision,"clear_expiry":true}),&output_token).await
                    },
                    CredentialCommand::Issue{request,output_token}=>zeesm::local_admin::credential(&socket,"/api/v1/credentials",zeesm::local_admin::read_document(&request)?,&output_token).await,
                    CredentialCommand::Rotate{principal,expected_revision,expires_at,clear_expiry,output_token}=>{
                        if principal.is_empty() || principal.len()>64 || !principal.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'-'|b'_')) {anyhow::bail!("invalid principal");}
                        zeesm::local_admin::credential(&socket,&format!("/api/v1/credentials/{principal}/rotate"),serde_json::json!({"expected_revision":expected_revision,"expires_at":expires_at,"clear_expiry":clear_expiry}),&output_token).await
                    }
                }
            })?;
            println!("{}", serde_json::to_string_pretty(&value)?);
            return Ok(());
        }
        Command::Serve {
            config,
            ready_file,
            #[cfg(feature = "self-update")]
            updates,
        } => {
            // The daemon writes keys, coordinator checkpoints and credentials (SQLite creates
            // its journal files with the umask): nothing it creates is for other users,
            // whatever umask its shell or container runtime started it with. Files that
            // others need, such as the API socket, set their mode explicitly.
            #[cfg(unix)]
            unsafe {
                libc::umask(0o077);
            }
            #[cfg(feature = "self-update")]
            let launch = zeesm::update::launch::Launch::new(&arguments[1..])?;
            // A version an update installed runs in place of this program from here on.
            #[cfg(feature = "self-update")]
            launch.give_way(&config)?;
            let start = Start {
                ready_file,
                #[cfg(feature = "self-update")]
                launch,
                #[cfg(feature = "self-update")]
                updates: zeesm::update::Options {
                    address: updates.updates,
                    roots: match updates.extra_roots {
                        Some(path) => zeesm::update::roots(&path)?,
                        None => vec![],
                    },
                },
            };
            (config, Some(start))
        }
        Command::Validate { config } => (config, None),
        Command::CatalogCompile { source, output } => {
            zeesm::profiles::compile_dir(&source, &output)?;
            println!("catalog compiled");
            return Ok(());
        }
        Command::CatalogVerify {
            list_url,
            target,
            package,
            output,
        } => {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .max_blocking_threads(1)
                .enable_all()
                .build()?;
            let source = runtime.block_on(zeesm::package_list::Source::open(&list_url))?;
            let listed = source.find(&target)?;
            let manifest = zeesm::catalog_package::unpack(listed, &package, &output)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "directory": output, "target": listed.target, "length": listed.length,
                    "sha512": listed.sha512, "manifest": manifest
                }))?
            );
            return Ok(());
        }
        #[cfg(feature = "mcp")]
        Command::Mcp {
            api,
            unix_socket,
            token_file,
            allow_control,
            ..
        } => {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let result = runtime.block_on(zeesm::mcp::stdio(
                api.as_deref().unwrap_or("http://127.0.0.1:8787"),
                token_file.as_deref(),
                unix_socket.as_deref(),
                allow_control,
            ));
            // Tokio's inherited stdin read is blocking and cannot be cancelled portably.
            runtime.shutdown_timeout(std::time::Duration::from_millis(100));
            return result;
        }
    };
    let mut config = Config::load(&path)?;
    let Some(start) = start else {
        println!("configuration is valid");
        return Ok(());
    };
    let source = std::fs::canonicalize(path)?;
    let mut lock = zeesm::data_directory::lock(&config.data_dir)?;
    if let Some(recovered) = zeesm::configuration_apply::recover_source(&config, &source)? {
        config = recovered;
    }
    match zeesm::storage_migration::startup(&config, &source)? {
        zeesm::storage_migration::Startup::Ready => {}
        // The data directory moved: follow it, and recover its own committed settings.
        zeesm::storage_migration::Startup::Moved(moved) => {
            lock = zeesm::data_directory::lock(&moved.data_dir)?;
            config = *moved;
            if let Some(recovered) = zeesm::configuration_apply::recover_source(&config, &source)? {
                config = recovered;
            }
        }
        zeesm::storage_migration::Startup::Resume(plan) => {
            config = migrate(config, &plan, &source, &mut lock)?;
        }
    }
    // Later passes start a configuration that a restart activation committed.
    let mut restarting = false;
    loop {
        if restarting {
            zeesm::fault::point("configuration.restarting");
        }
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(zeesm::config::RUNTIME_THREADS)
            .max_blocking_threads(zeesm::config::RUNTIME_THREADS)
            .enable_all()
            .build()?;
        let result = runtime.block_on(run(config.clone(), source.clone(), &start, restarting));
        restarting = true;
        let result = match result {
            Err(error) => match runtime.block_on(zeesm::configuration_apply::rollback_source(
                &config, &source,
            ))? {
                Some(previous) => {
                    tracing::warn!(error = %format!("{error:#}"), "configuration startup failed; recovering previous settings");
                    Ok(Some(Next::Config(Box::new(previous))))
                }
                None => Err(error),
            },
            result => result,
        };
        runtime.shutdown_timeout(std::time::Duration::from_millis(100));
        match result? {
            Some(Next::Config(next)) => config = *next,
            Some(Next::Migrate(plan)) => config = migrate(config, &plan, &source, &mut lock)?,
            #[cfg(feature = "self-update")]
            Some(Next::Update) => {
                // The updated version takes the data directory over.
                drop(lock);
                start.launch.restart(&source)?;
                lock = zeesm::data_directory::lock(&config.data_dir)?;
            }
            None => return Ok(()),
        }
    }
}
/// `zeesm module --endpoint <socket or pipe> --data <folder> [--memory-mib n] [--core-uid uid]`:
/// zeesm as HomeSM's Zigbee module. Log lines go to standard error, where HomeSM's module host
/// keeps the last of them; `HOMESM_LOG` (`debug`, `trace`, `warn`) or `RUST_LOG` choose how many.
#[cfg(feature = "homesm-module")]
fn module(arguments: &[String]) -> Result<()> {
    use tracing_subscriber::{Layer, layer::SubscriberExt, util::SubscriberInitExt};
    let default = match std::env::var("HOMESM_LOG").unwrap_or_default().as_str() {
        "trace" => "zeesm=trace",
        "debug" => "zeesm=debug",
        "warn" => "zeesm=warn",
        _ => "zeesm=info",
    };
    let filter =
        tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| default.into());
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .with_ansi(false)
                .with_filter(filter),
        )
        .init();
    // Nothing the module writes (network keys, checkpoints) is for other users; the module
    // socket sets its own mode.
    #[cfg(unix)]
    unsafe {
        libc::umask(0o077);
    }
    zeesm::homesm::run(arguments)
}
#[cfg(not(feature = "homesm-module"))]
fn module(_arguments: &[String]) -> Result<()> {
    anyhow::bail!("this zeesm build has no HomeSM module role (feature homesm-module)")
}
/// What the command line gives every runtime of `zeesm serve`.
struct Start {
    ready_file: Option<PathBuf>,
    #[cfg(feature = "self-update")]
    launch: zeesm::update::launch::Launch,
    #[cfg(feature = "self-update")]
    updates: zeesm::update::Options,
}
/// What the process owner does after a runtime stops.
enum Next {
    /// Start again with these settings.
    Config(Box<Config>),
    /// Move the data directory, then start again.
    Migrate(zeesm::storage_migration::Plan),
    /// Start the version an update installed.
    #[cfg(feature = "self-update")]
    Update,
}
/// A change that ended the runtime to be applied.
enum Restart {
    Change(Box<zeesm::configuration_apply::PreparedChange>),
    Migrate(zeesm::storage_migration::Plan),
    #[cfg(feature = "self-update")]
    Update,
}
/// Run a storage migration with the previous directory locked. On success the new
/// directory is locked and used; on failure the previous one stays in use and the reason is
/// kept for the operation's outcome.
fn migrate(
    config: Config,
    plan: &zeesm::storage_migration::Plan,
    source: &std::path::Path,
    lock: &mut std::fs::File,
) -> Result<Config> {
    match zeesm::storage_migration::relocate(&config, plan, source) {
        Ok(moved) => {
            *lock = zeesm::data_directory::lock(&moved.data_dir)?;
            Ok(moved)
        }
        Err(error) => {
            tracing::error!(error = %format!("{error:#}"), "storage migration failed; the data directory stays in use");
            zeesm::storage_migration::failed(plan, &error)?;
            Ok(config)
        }
    }
}
/// Replace the ready file with the API's bound address: a sibling temporary file renamed
/// over it, so a reader sees either no file or the whole address.
fn write_ready_file(path: &std::path::Path, address: std::net::SocketAddr) -> Result<()> {
    let temporary = path.with_extension("partial");
    std::fs::write(&temporary, address.to_string())
        .and_then(|()| std::fs::rename(&temporary, path))
        .with_context(|| format!("cannot write ready file {}", path.display()))
}
/// Tell those waiting that the API is ready: the ready file, and the service manager when it
/// started the daemon with a notification socket (systemd `Type=notify`).
fn announce_ready(
    ready_file: Option<&std::path::Path>,
    address: std::net::SocketAddr,
) -> Result<()> {
    if let Some(path) = ready_file {
        write_ready_file(path, address)?;
    }
    #[cfg(unix)]
    zeesm::service_notify::ready().context("cannot notify the service manager")?;
    Ok(())
}
async fn run(
    mut config: Config,
    source: PathBuf,
    start: &Start,
    restarting: bool,
) -> Result<Option<Next>> {
    use zeesm::configuration_apply::{Command as ConfigurationCommand, Controller};
    anyhow::ensure!(
        !(restarting && zeesm::fault::fails_once("configuration.start")),
        "injected start failure"
    );
    let ui = zeesm::api::prepare_assets(&config)?;
    let prepared = zeesm::server::Prepared::bind(&config.api).await?;
    #[cfg(feature = "mqtt")]
    let mqtt = if config.mqtt.enabled {
        Some(zeesm::mqtt::Prepared::new(config.clone())?)
    } else {
        None
    };
    let (mut controller, requests) = Controller::new(source.clone());
    #[cfg(feature = "self-update")]
    let updates = zeesm::update::Updates::start(
        start.updates.clone(),
        start.launch.clone(),
        &config.data_dir,
        &source,
    )?;
    let app = App::start_managed(config.clone(), requests, source).await?;
    // Saving stopped networks to disk and loading them rewrites the file; follow it.
    let mut memberships = app.memberships();
    let api_state = zeesm::api::ApiState::new(app.clone(), &config);
    #[cfg(feature = "self-update")]
    let api_state = api_state.with_updates(updates.clone());
    let router = zeesm::api::router_with_state(api_state.clone(), &config, ui)?;
    let (router, routes) = zeesm::api::reloadable(router);
    #[cfg(feature = "mqtt")]
    let mut mqtt = mqtt
        .into_iter()
        .map(|prepared| prepared.start(app.clone()))
        .collect::<Vec<_>>();
    if restarting {
        zeesm::fault::point("configuration.started");
    }
    if let Err(error) = Controller::command(&app, ConfigurationCommand::FinishRecovery).await {
        #[cfg(feature = "mqtt")]
        for task in mqtt.drain(..) {
            task.abort();
            let _ = task.await;
        }
        let _ = app.shutdown().await;
        return Err(error);
    }
    let address = prepared.local_addr()?;
    tracing::info!(%address, "zeesm API ready");
    if let Err(error) = announce_ready(start.ready_file.as_deref(), address) {
        #[cfg(feature = "mqtt")]
        for task in mqtt.drain(..) {
            task.abort();
            let _ = task.await;
        }
        let _ = app.shutdown().await;
        return Err(error);
    }
    // Start-up is over: the pages only it used need not stay in memory.
    zeesm::working_set::release_after_start_up();
    let (stop, mut stopping) = tokio::sync::watch::channel(false);
    let mut server = tokio::spawn(zeesm::server::serve(
        prepared.clone(),
        router,
        app.sizing().connections.semaphore(),
        async move {
            let _ = stopping.wait_for(|stopped| *stopped).await;
        },
    ));
    let signal = async {
        #[cfg(unix)]
        {
            let mut term =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).unwrap();
            tokio::select! {_=tokio::signal::ctrl_c()=>{},_=term.recv()=>{}}
        }
        // Ctrl+Break, closing the console window, signing out or shutting Windows down also
        // stop the daemon in order; Windows allows a few seconds before it ends the process.
        #[cfg(windows)]
        {
            use tokio::signal::windows;
            let (mut brk, mut close, mut logoff, mut shutdown) = (
                windows::ctrl_break().unwrap(),
                windows::ctrl_close().unwrap(),
                windows::ctrl_logoff().unwrap(),
                windows::ctrl_shutdown().unwrap(),
            );
            tokio::select! {_=tokio::signal::ctrl_c()=>{},_=brk.recv()=>{},_=close.recv()=>{},_=logoff.recv()=>{},_=shutdown.recv()=>{}}
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = tokio::signal::ctrl_c().await;
        }
    };
    tokio::pin!(signal);
    #[cfg(feature = "self-update")]
    let updated = async {
        updates.restart().await;
        Restart::Update
    };
    #[cfg(not(feature = "self-update"))]
    let updated = std::future::pending::<Restart>();
    tokio::pin!(updated);
    // Saving a stopped network to disk or loading it rewrote the configuration file: follow
    // it, and give a loaded network its MQTT session (a saved one ends its own).
    macro_rules! follow_memberships {
        () => {
            if let Ok(current) = app.configuration().await {
                #[cfg(feature = "mqtt")]
                {
                    if current.mqtt.enabled
                        && let Ok(prepared) = zeesm::mqtt::Prepared::new(current.clone())
                        && let Some(prepared) = prepared.only_new_networks(&config)
                    {
                        mqtt.push(prepared.start(app.clone()));
                    }
                }
                config = current;
            }
        };
    }
    let mut server_result = None;
    let mut restart = None;
    let mut failure = None;
    loop {
        tokio::select! {
            result=&mut server=>{server_result=Some(result);break;},
            _=&mut signal=>break,
            update=&mut updated=>{restart=Some(update);break;},
            changed=memberships.changed()=>{
                if changed.is_err(){break;}
                follow_memberships!();
            },
            work=controller.next()=>{
                let Some(work)=work else {break};
                // Networks saved or loaded since the last change are part of the base.
                if memberships.has_changed().unwrap_or(false) {
                    memberships.mark_unchanged();
                    follow_memberships!();
                }
                let operation=async {
                    let change=match controller.execute(&app,&config,Some(&prepared),work).await? {
                        None=>return Ok(None),
                        Some(zeesm::configuration_apply::Executed::Migration(plan))=>return Ok(Some(Restart::Migrate(plan))),
                        Some(zeesm::configuration_apply::Executed::Change(change))=>*change,
                    };
                    if !controller.commit(&app,&change,&config).await? {return Ok(None);}
                    if change.restart {return Ok(Some(Restart::Change(Box::new(change))));}
                    if !change.network_edit {
                        let router=zeesm::api::router_with_state(api_state.clone(),&change.candidate,change.inputs.ui)?;
                        let _ = routes.send_replace(router);
                    }
                    Controller::command(&app,ConfigurationCommand::Activate{id:change.id,candidate:Box::new(change.candidate.clone()),credentials:change.inputs.credentials}).await?;
                    #[cfg(feature="mqtt")] {
                        if change.network_edit {
                            if let Some(prepared)=change.inputs.mqtt.and_then(|p|p.only_new_networks(&config)) {
                                mqtt.push(prepared.start(app.clone()));
                            }
                        } else {
                            for task in mqtt.drain(..) {task.abort();let _=task.await;}
                            if let Some(prepared)=change.inputs.mqtt {mqtt.push(prepared.start(app.clone()));}
                        }
                    }
                    if !change.network_edit && zeesm::connector_settings::released(&config,&change.candidate) {
                        let sessions=if change.candidate.mqtt.enabled {change.candidate.networks.iter().filter(|n|!change.candidate.mqtt.excluded_networks.contains(&n.id)).count()} else {0};
                        tokio::spawn(zeesm::connector_settings::release_memory(sessions));
                    }
                    config=change.candidate;
                    Ok::<_,anyhow::Error>(None)
                };
                tokio::pin!(operation);
                let result=tokio::select! {result=&mut operation=>Some(result),_=&mut signal=>None};
                let Some(result)=result else {break};
                match result {Ok(Some(change))=>{restart=Some(change);break;},Ok(None)=>{},Err(error)=>{failure=Some(error);break;}}
            }
        }
    }
    app.begin_shutdown();
    let _ = stop.send(true);
    #[cfg(feature = "mqtt")]
    for task in mqtt {
        task.abort();
        let _ = task.await;
    }
    let result = tokio::time::timeout(zeesm::app::SHUTDOWN, async {
        let (server_result, application) = tokio::join!(
            async {
                match server_result {
                    Some(result) => result,
                    None => server.await,
                }
            },
            app.shutdown()
        );
        application?;
        server_result??;
        Ok::<_, anyhow::Error>(())
    })
    .await
    .context("shutdown exceeded its deadline")?;
    match result {
        // Warnings left on networks by an otherwise complete shutdown do not undo settings
        // committed for this restart; the restarted gateway starts with them.
        Err(error) if restart.is_some() && error.is::<zeesm::app::ShutdownWarnings>() => {
            tracing::warn!(error = %format!("{error:#}"), "restarting with the committed settings");
        }
        result => result?,
    }
    if let Some(error) = failure {
        return Err(error);
    }
    Ok(restart.map(|restart| match restart {
        Restart::Change(change) => Next::Config(Box::new(change.candidate)),
        Restart::Migrate(plan) => Next::Migrate(plan),
        #[cfg(feature = "self-update")]
        Restart::Update => Next::Update,
    }))
}
