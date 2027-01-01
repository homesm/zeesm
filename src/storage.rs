use crate::model::{Inventory, Operation};
use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use std::{path::Path, sync::mpsc};
use tokio::sync::oneshot;
/// The database page cache after the startup load, in KiB, whatever the number of networks
/// and devices: the file it caches stays in the kernel's reclaimable page cache.
const CACHE_KIB: i64 = 256;
/// Prepared statements the storage worker keeps for reuse.
const STATEMENTS: usize = 32;
/// Statements a caller adds to an inventory commit. They run in the same transaction after
/// the inventory rows, so the rows and the caller's own table change together; an error
/// rolls the whole commit back. Used for writes that move records between the inventory and
/// another table, which must not delete or insert inventory rows themselves: the inventory
/// writer's per-section and per-entry caches would no longer describe the stored rows.
pub(crate) type Extra = Box<dyn FnOnce(&Connection) -> Result<()> + Send + Sync>;
#[path = "storage_activation.rs"]
pub(crate) mod activation;
#[path = "storage_artifacts.rs"]
mod artifacts;
#[path = "storage_battery.rs"]
mod battery_history;
#[path = "storage_capacity.rs"]
mod capacity;
#[path = "storage_catalog_selection.rs"]
mod catalog_selection;
#[path = "storage_catalogs.rs"]
mod catalogs;
#[path = "storage_configuration.rs"]
mod configuration;
#[path = "storage_inventory.rs"]
mod entries;
#[path = "storage_formation.rs"]
mod formation;
#[path = "storage_identities.rs"]
pub(crate) mod identities;
#[path = "storage_local_profiles.rs"]
pub(crate) mod local_profiles;
#[path = "storage_recovery.rs"]
mod recovery;
#[path = "storage_relocation.rs"]
pub(crate) mod relocation;
#[path = "storage_saved.rs"]
pub(crate) mod saved;
#[path = "storage_schema.rs"]
mod schema;
#[path = "storage_state.rs"]
mod state;
#[path = "storage_ui_settings.rs"]
pub(crate) mod ui_settings;

/// The storage schema this program writes; it opens databases of this one and earlier ones.
#[cfg(feature = "self-update")]
pub(crate) const SCHEMA: i64 = schema::VERSION;

/// One stored operation row: its principal and request digest (columns the body omits), its
/// target (read from the body for scope checks) and the body.
pub(crate) struct StoredOperation {
    pub id: uuid::Uuid,
    pub principal: String,
    pub hash: String,
    pub target: crate::model::Target,
    pub body: Box<[u8]>,
}
/// The operation a principal's request ID admitted: its ID, request digest and status.
pub(crate) type StoredRequest = Option<(uuid::Uuid, String, String)>;
/// Rows a history page reads per storage job, and their combined body bytes.
const PAGE_ROWS: usize = 32;
const PAGE_BYTES: usize = 1024 * 1024;

enum Job {
    Formation(
        crate::formation::Change,
        oneshot::Sender<crate::model::ApiResult<crate::formation::Outcome>>,
    ),
    Recovery(
        crate::recovery::Change,
        oneshot::Sender<crate::model::ApiResult<crate::recovery::Outcome>>,
    ),
    CatalogSelection(
        crate::catalog_selection::Request,
        oneshot::Sender<crate::model::ApiResult<serde_json::Value>>,
    ),
    Catalog(
        crate::catalog_install::Request,
        oneshot::Sender<crate::model::ApiResult<serde_json::Value>>,
    ),
    Capacity(
        Box<Inventory>,
        oneshot::Sender<Result<Vec<crate::configuration::Issue>>>,
    ),
    Activation(
        activation::Change,
        oneshot::Sender<Result<activation::Applied>>,
    ),
    Configuration(String, String, oneshot::Sender<Result<i64>>),
    PreviousConfiguration(oneshot::Sender<Result<Option<serde_json::Value>>>),
    Artifact(
        crate::artifacts::Request,
        oneshot::Sender<crate::model::ApiResult<Option<crate::artifacts::Metadata>>>,
    ),
    OperationRecord(uuid::Uuid, oneshot::Sender<Result<StoredOperation>>),
    OperationRequest(String, uuid::Uuid, oneshot::Sender<Result<StoredRequest>>),
    OperationPage(
        Option<uuid::Uuid>,
        Option<String>,
        oneshot::Sender<Result<Vec<StoredOperation>>>,
    ),
    #[cfg(any(feature = "mqtt", feature = "zha"))]
    Discovery(
        crate::mqtt_discovery::Request,
        oneshot::Sender<Result<serde_json::Value>>,
    ),
    Inventory(Inventory, oneshot::Sender<Result<()>>),
    Observations(
        Vec<(String, crate::model::Observation)>,
        oneshot::Sender<Result<()>>,
    ),
    Operations(
        Vec<Operation>,
        Option<Inventory>,
        Option<Extra>,
        oneshot::Sender<Result<Option<Inventory>>>,
    ),
    Shutdown(oneshot::Sender<Result<()>>),
    Prune(Vec<uuid::Uuid>, oneshot::Sender<Result<()>>),
    Battery(
        battery_history::Request,
        oneshot::Sender<Result<battery_history::Reply>>,
    ),
    Saved(saved::Request, oneshot::Sender<Result<saved::Reply>>),
    Identities(
        identities::Request,
        oneshot::Sender<Result<identities::Reply>>,
    ),
    LocalProfile(
        String,
        oneshot::Sender<Result<Option<local_profiles::Record>>>,
    ),
    UiSettings(
        ui_settings::Request,
        oneshot::Sender<crate::model::ApiResult<crate::ui_settings::Stored>>,
    ),
}
#[derive(Clone)]
pub struct Store {
    tx: mpsc::SyncSender<Job>,
    healthy: std::sync::Arc<std::sync::atomic::AtomicBool>,
}
pub struct Loaded {
    pub(crate) creations: std::collections::BTreeMap<uuid::Uuid, crate::formation::Intent>,
    pub(crate) restores: std::collections::BTreeMap<uuid::Uuid, crate::recovery::Intent>,
    pub inventory: Inventory,
    pub(crate) operations: crate::operation_log::Log,
    pub(crate) activation: Option<activation::Pending>,
    /// Networks saved on disk at startup; read once to reconcile the configuration file.
    pub(crate) saved: std::collections::BTreeSet<uuid::Uuid>,
    /// Installed local profiles with their source, read once to build the local layer.
    pub(crate) local_profiles: Vec<local_profiles::Record>,
}

/// Bytes the connection's page cache holds (`SQLITE_DBSTATUS_CACHE_USED`), or -1 when SQLite
/// cannot say.
pub(crate) fn cache_used(conn: &Connection) -> i64 {
    let (mut current, mut highwater) = (0, 0);
    // SAFETY: the handle stays valid while `conn` is borrowed, and the call only reads counters.
    let status = unsafe {
        rusqlite::ffi::sqlite3_db_status(
            conn.handle(),
            rusqlite::ffi::SQLITE_DBSTATUS_CACHE_USED,
            &mut current,
            &mut highwater,
            0,
        )
    };
    if status == rusqlite::ffi::SQLITE_OK {
        i64::from(current)
    } else {
        -1
    }
}
impl Store {
    /// Used only by explicit development-catalog startup preflight. This
    /// read-only probe must not migrate or recover storage before local input
    /// validation; managed selections supersede that original mutable file.
    pub(crate) fn catalog_selected(dir: &Path) -> Result<bool> {
        let path = dir.join("zeesm.sqlite");
        if !path.try_exists()? {
            return Ok(false);
        }
        let conn = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA busy_timeout=50;")?;
        Ok(catalog_selection::load(&conn)?.active.is_some())
    }
    #[cfg(test)]
    pub(crate) fn unconnected() -> Self {
        Self {
            tx: mpsc::sync_channel(1).0,
            healthy: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
        }
    }
    pub fn open(dir: &Path) -> Result<(Self, Loaded)> {
        std::fs::create_dir_all(dir)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        let file_limit = Budget::FILE_LIMIT as u64;
        let path = dir.join("zeesm.sqlite");
        let existed = path.try_exists()?;
        // SQLite gives its write-ahead log and shared-memory files the database file's mode
        // when it creates them: create the database owner-only before SQLite opens it, and
        // correct journal files a looser earlier start left behind.
        #[cfg(unix)]
        {
            use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
            if !existed {
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(&path)?;
            }
            for name in ["zeesm.sqlite", "zeesm.sqlite-wal", "zeesm.sqlite-shm"] {
                let file = dir.join(name);
                match std::fs::symlink_metadata(&file) {
                    Ok(metadata) if metadata.is_file() => {
                        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))?
                    }
                    Ok(_) => anyhow::bail!("{name} must be a regular file"),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
        let mut conn = Connection::open(&path)?;
        let empty = schema::inspect(&conn, file_limit, !existed)?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON; PRAGMA cache_size=-2048;")?;
        if empty {
            schema::create(&mut conn)?;
        } else {
            schema::upgrade(&mut conn)?;
        }
        let budget = Budget::new(dir);
        // The startup load reads each row once; later writes and reads touch few pages.
        conn.pragma_update(None, "cache_size", -2048)?;
        conn.pragma_update(None, "wal_autocheckpoint", 2048)?;
        // The worker's frequent statements (operation, inventory-entry, observation and journal
        // writes and reads) stay prepared instead of being parsed for every write; rusqlite's
        // default of 16 is fewer than they are. A statement takes memory only once used.
        conn.set_prepared_statement_cache_capacity(STATEMENTS);
        conn.pragma_update(None, "journal_size_limit", budget.wal_bytes as i64)?;
        let page_size: i64 = conn.pragma_query_value(None, "page_size", |r| r.get(0))?;
        conn.pragma_update(None, "max_page_count", file_limit as i64 / page_size)?;
        let stats = conn.query_row(
            "SELECT count(*),coalesce(sum(length(CAST(body AS BLOB))),0) FROM operations",
            [],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        )?;
        if stats.0 > budget.operation_count || stats.1 > budget.operation_bytes {
            anyhow::bail!("stored operations exceed the storage limit");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(
                dir.join("zeesm.sqlite"),
                std::fs::Permissions::from_mode(0o600),
            )?;
        }
        let oversized: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM operations WHERE length(CAST(body AS BLOB))>262144)",
            [],
            |row| row.get(0),
        )?;
        if oversized {
            anyhow::bail!("stored record exceeds the storage limit");
        }
        let (mut inventory, fingerprints): (Inventory, _) =
            match entries::read(&conn, budget.operation_bytes as usize)? {
                Some((text, fingerprints)) => (serde_json::from_str(&text)?, fingerprints),
                None => (Inventory::default(), None),
            };
        for network in inventory.networks.values_mut() {
            let firmware = network.firmware.take();
            network.set_firmware(firmware);
        }
        let device_limit = crate::config::DEVICE_LIMIT;
        if inventory.resources.len() > device_limit
            || inventory.removed_resources.len() > device_limit
        {
            anyhow::bail!("stored devices exceed the gateway's device limit");
        }
        if inventory.managed_credentials.len() > 65 {
            anyhow::bail!("stored credential quota exceeded");
        }
        for (principal, credential) in &inventory.managed_credentials {
            credential.validate()?;
            if principal != &credential.principal {
                anyhow::bail!("stored credential identity mismatch");
            }
        }
        if let Some(password) = &inventory.browser_password {
            password.validate()?;
        }
        if inventory
            .topology
            .keys()
            .any(|id| !inventory.networks.contains_key(id))
        {
            anyhow::bail!("stored topology refers to an unknown network");
        }
        if inventory.networks.iter().any(|(id, value)| *id != value.id)
            || inventory.resources.iter().any(|(id, value)| {
                *id != value.id || !inventory.networks.contains_key(&value.network_id)
            })
            || inventory.removed_resources.iter().any(|(id, value)| {
                *id != value.id || *id != value.resource.id || inventory.resources.contains_key(id)
            })
        {
            anyhow::bail!(
                "stored inventory identities are inconsistent; preserve data for recovery"
            );
        }
        let state_stats = state::load(&conn, &budget, &mut inventory)?;
        let mut operations = crate::operation_log::Log::default();
        {
            let mut statement =
                conn.prepare("SELECT principal,hash,body,id,request_id FROM operations")?;
            let rows = statement.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                ))
            })?;
            for row in rows {
                let (principal, hash, body, id, request_id) = row?;
                let mut op: Operation = serde_json::from_str(&body)?;
                if op.operation_id.to_string() != id
                    || op.request_id.to_string() != request_id
                    || principal.is_empty()
                    || principal.len() > 64
                    || op.target.kind.len() > 32
                    || op.target.id.len() > 512
                    || hash.len() != 64
                    || !hash.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    anyhow::bail!(
                        "stored operation identity is inconsistent; preserve data for recovery"
                    );
                }
                op.principal_id = principal;
                op.request_hash = hash;
                if !matches!(
                    op.status.as_str(),
                    "queued"
                        | "running"
                        | "succeeded"
                        | "failed"
                        | "unknown"
                        | "expired"
                        | "cancelled"
                ) {
                    anyhow::bail!("stored operation status is invalid");
                }
                operations.insert_stored(op.operation_id, op);
                if operations.values().count() > 1024 {
                    anyhow::bail!("stored active operations exceed the queue limit");
                }
            }
        }
        let operations = operations.loaded();
        artifacts::repair_removed_exports(&conn)?;
        artifacts::validate(&conn)?;
        catalogs::validate(&conn)?;
        catalog_selection::validate(&conn, &inventory)?;
        configuration::load(&conn)?;
        let activation = activation::load(&conn)?;
        let saved_networks = saved::ids(&conn)?;
        let restores = recovery::load(&conn, &inventory, &saved_networks)?;
        let creations = formation::load(&conn, &inventory, &saved_networks)?;
        schema::mark(&mut conn)?;
        let local_profile_rows = local_profiles::load(&conn)?;
        let battery_rows = battery_history::load(&conn, &inventory, &saved::devices(&conn)?)?;
        identities::load(&conn, &inventory, &saved_networks)?;
        let battery_limit = battery_history::limit();
        let catalog_directory = dir.join("catalogs");
        catalog_selection::recover(&conn, &catalog_directory)?;
        catalogs::recover(&mut conn, &catalog_directory, None)?;
        let artifact_directory = dir.join("artifacts");
        artifacts::apply(
            &mut conn,
            &artifact_directory,
            crate::artifacts::Request::Cleanup {
                held: vec![],
                recovery: true,
            },
        )
        .map_err(|_| anyhow::anyhow!("artifact recovery failed; preserve stored data"))?;
        // The inventory, journals and overlay were read once through this connection and now
        // live in the actor: release the pages cached while reading them. From here on the
        // cache stays small whatever the load: its pages are copies of the file, which the
        // kernel's page cache keeps reclaimable, and writes touch few pages each.
        let loaded = cache_used(&conn);
        conn.execute_batch("PRAGMA shrink_memory")?;
        conn.pragma_update(None, "cache_size", -CACHE_KIB)?;
        tracing::info!(
            loaded_bytes = loaded,
            kept_bytes = cache_used(&conn),
            "SQLite page cache released after the startup load"
        );
        let (tx, rx) = mpsc::sync_channel(128);
        let healthy = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let worker_health = healthy.clone();
        let mut activation_pending = activation.is_some();
        std::thread::Builder::new().name("zeesm-sqlite".into()).spawn(move || {
            let mut stats=stats;
            let mut fingerprints=fingerprints;
            let mut state_stats=state_stats;
            let mut battery_rows=battery_rows;
            // Debug builds let tests slow the commit that admits an operation, as slow flash does.
            #[cfg(debug_assertions)]
            let admission_delay=std::env::var("ZEESM_TEST_ADMISSION_COMMIT_MS").ok().and_then(|v|v.parse().ok()).map(std::time::Duration::from_millis);
            for job in rx {
                #[cfg(debug_assertions)]
                if let (Some(delay),Job::Operations(operations,..))=(admission_delay,&job) && operations.iter().any(|o|o.status=="queued") {std::thread::sleep(delay);}
                match job {
                    Job::Formation(change,reply)=>{
                        let read_only=change.read_only();
                        if activation_pending && !read_only {let _=reply.send(Err(crate::model::ApiError::new(503,"configuration_activating","Configuration activation is in progress.")));continue;}
                        let result=(if read_only{Ok(())}else{guard_wal(&conn,&budget)}).map_err(|_|crate::model::ApiError::unavailable()).and_then(|()|formation::apply(&mut conn,&budget,&mut stats,&mut state_stats,change));
                        if !read_only {fingerprints=None;}
                        if result.as_ref().is_err_and(|e|e.status==503){worker_health.store(false,std::sync::atomic::Ordering::Relaxed);}else if !read_only&&result.is_ok(){worker_health.store(true,std::sync::atomic::Ordering::Relaxed);}
                        let _=reply.send(result);
                    },
                    Job::Recovery(change,reply)=>{
                        let read_only=change.read_only();
                        // Activation shutdown retains stopped-source counters; startup invalidates
                        // them before attachment. Restore writes remain blocked during activation.
                        let checkpoint=matches!(&change,crate::recovery::Change::Checkpoint{..});
                        if activation_pending && !read_only && !checkpoint && !matches!(&change,crate::recovery::Change::Invalidate{..}) {
                            let _=reply.send(Err(crate::model::ApiError::new(503,"configuration_activating","Configuration activation is in progress.")));continue;
                        }
                        let result=(if read_only {Ok(())} else {guard_wal(&conn,&budget)}).map_err(|_|crate::model::ApiError::unavailable())
                            .and_then(|()|recovery::apply(&mut conn,&budget,&mut stats,&mut state_stats,change));
                        if result.as_ref().is_err_and(|e|e.status==503) {worker_health.store(false,std::sync::atomic::Ordering::Relaxed);}
                        else if !read_only && result.is_ok() {worker_health.store(true,std::sync::atomic::Ordering::Relaxed);}
                        let _=reply.send(result);
                    },
                    Job::CatalogSelection(request,reply)=>{
                        let read_only=request.read_only();
                        if activation_pending && !read_only {
                            let _=reply.send(Err(crate::model::ApiError::new(503,"configuration_activating","Configuration activation is in progress.")));
                            continue;
                        }
                        let result=(if read_only {Ok(())} else {guard_wal(&conn,&budget)}).map_err(|_|crate::model::ApiError::unavailable())
                            .and_then(|()|catalog_selection::apply(&mut conn,&catalog_directory,&budget,&mut stats,&mut state_stats,request));
                        if result.as_ref().is_err_and(|e|e.status==503) {worker_health.store(false,std::sync::atomic::Ordering::Relaxed);}
                        else if !read_only && result.is_ok() {worker_health.store(true,std::sync::atomic::Ordering::Relaxed);}
                        let _=reply.send(result);
                    },
                    Job::Catalog(request,reply)=>{
                        let read_only=request.read_only();
                        if activation_pending && !read_only {
                            let _=reply.send(Err(crate::model::ApiError::new(503,"configuration_activating","Configuration activation is in progress.")));
                            continue;
                        }
                        let result=(if read_only {Ok(())} else {guard_wal(&conn,&budget)}).map_err(|_|crate::model::ApiError::unavailable())
                            .and_then(|()|catalogs::apply(&mut conn,&catalog_directory,&budget,&mut stats,request));
                        if result.as_ref().is_err_and(|e|e.status==503) {worker_health.store(false,std::sync::atomic::Ordering::Relaxed);}
                        else if !read_only && result.is_ok() {worker_health.store(true,std::sync::atomic::Ordering::Relaxed);}
                        let _=reply.send(result);
                    },
                    Job::Capacity(inventory,reply)=>{
                        let selected=Budget::new(artifact_directory.parent().unwrap());
                        let result=capacity::check(&conn,&selected,Some(&inventory));
                        if result.is_err() {worker_health.store(false,std::sync::atomic::Ordering::Relaxed);}
                        let _=reply.send(result);
                    },
                    Job::Activation(change,reply)=>{
                        let completes=matches!(&change,activation::Change::Finish{..}|activation::Change::Abandon{..});
                        let result=activation::apply(&mut conn,&budget,&mut stats,&mut state_stats,change);
                        fingerprints=None;
                        if result.is_ok() {worker_health.store(true,std::sync::atomic::Ordering::Relaxed);}
                        else if result.as_ref().is_err_and(|error|error.downcast_ref::<capacity::Exceeded>().is_none()) {worker_health.store(false,std::sync::atomic::Ordering::Relaxed);}
                        if result.is_ok() {activation_pending = !completes;}
                        let _=reply.send(result);
                    },
                    Job::Configuration(document,fingerprint,reply)=>{
                        let result=guard_wal(&conn,&budget).and_then(|()|configuration::commit(&mut conn,document,fingerprint));
                        worker_health.store(result.is_ok(),std::sync::atomic::Ordering::Relaxed);
                        let _=reply.send(result);
                    }
                    Job::PreviousConfiguration(reply)=>{
                        let result=configuration::previous(&conn).and_then(|record|record.map(|record|{
                            let config=record.decode()?;
                            crate::configuration::view(&config,record.revision).map_err(|_|anyhow::anyhow!("configuration view failed"))
                        }).transpose());
                        if result.is_err(){worker_health.store(false,std::sync::atomic::Ordering::Relaxed);}
                        let _=reply.send(result);
                    }
                    Job::Artifact(request,reply)=>{
                        if activation_pending && matches!(&request,crate::artifacts::Request::Reserve(_) | crate::artifacts::Request::PublishBackup { .. }) {
                            let _=reply.send(Err(crate::model::ApiError::new(503,"configuration_activating","Configuration activation is in progress; retry after it completes.")));
                            continue;
                        }
                        let read_only=request.read_only();
                        let result=(if read_only {Ok(())} else {guard_wal(&conn,&budget)}).map_err(|_|crate::model::ApiError::unavailable())
                            .and_then(|()|match request {
                                crate::artifacts::Request::PublishBackup {metadata,operation}=>artifacts::publish_backup(&mut conn,&artifact_directory,&budget,&mut stats,metadata,*operation),
                                request=>artifacts::apply(&mut conn,&artifact_directory,request),
                            });
                        if result.as_ref().is_err_and(|e|e.status==503) {worker_health.store(false,std::sync::atomic::Ordering::Relaxed);}
                        else if !read_only && result.is_ok() {worker_health.store(true,std::sync::atomic::Ordering::Relaxed);}
                        let _=reply.send(result);
                    }
                    Job::OperationRecord(id,reply)=>{
                        // The index names this operation, so a missing row is a storage fault.
                        let result=conn.query_row(&format!("{STORED} WHERE id=?1"),[id.to_string()],stored_operation).map_err(anyhow::Error::from)
                            .and_then(|row|{anyhow::ensure!(row.id==id&&row.body.len()<=262144,"stored operation is inconsistent");Ok(row)});
                        if result.is_err(){worker_health.store(false,std::sync::atomic::Ordering::Relaxed);}
                        let _=reply.send(result);
                    }
                    Job::OperationRequest(principal,request,reply)=>{
                        let result=conn.query_row("SELECT id,hash,json_extract(body,'$.status') FROM operations WHERE principal=?1 AND request_id=?2",[principal,request.to_string()],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?))).optional().map_err(anyhow::Error::from)
                            .and_then(|row|row.map(|(id,hash,status)|Ok((id.parse::<uuid::Uuid>()?,hash,status))).transpose());
                        if result.is_err(){worker_health.store(false,std::sync::atomic::Ordering::Relaxed);}
                        let _=reply.send(result);
                    }
                    Job::OperationPage(after,principal,reply)=>{
                        let result=(||->Result<Vec<StoredOperation>> {
                            let after=after.map_or_else(String::new,|id|id.to_string());
                            let condition=if principal.is_some() {"WHERE id>?1 AND principal=?2"} else {"WHERE id>?1"};
                            let mut statement=conn.prepare_cached(&format!("{STORED} {condition} ORDER BY id LIMIT {PAGE_ROWS}"))?;
                            let mut rows=match &principal {
                                Some(principal)=>statement.query(params![after,principal])?,
                                None=>statement.query(params![after])?,
                            };
                            let (mut page,mut bytes)=(vec![],0);
                            while let Some(row)=rows.next()? {
                                let row=stored_operation(row)?;
                                anyhow::ensure!(row.body.len()<=262144,"operation body exceeds budget");
                                if bytes+row.body.len()>PAGE_BYTES {break;}
                                bytes+=row.body.len();
                                page.push(row);
                            }
                            Ok(page)
                        })();
                        if result.is_err(){worker_health.store(false,std::sync::atomic::Ordering::Relaxed);}
                        let _=reply.send(result);
                    }
                    #[cfg(any(feature="mqtt",feature="zha"))]
                    Job::Discovery(request,reply)=>{let read_only=matches!(request,crate::mqtt_discovery::Request::OwnedComponents|crate::mqtt_discovery::Request::Networks);let result=(if read_only {Ok(())} else {guard_wal(&conn,&budget)}).and_then(|()|crate::mqtt_discovery::apply(&mut conn,request));if !read_only || result.is_err() {worker_health.store(result.is_ok(),std::sync::atomic::Ordering::Relaxed);}let _=reply.send(result);}
                    Job::Inventory(value,reply)=>{let result=write(&mut conn,&budget,&mut stats,&mut state_stats,&mut fingerprints,vec![],Some((&value,None)));worker_health.store(result.is_ok(),std::sync::atomic::Ordering::Relaxed);let _=reply.send(result);}
                    Job::Operations(operations,inventory,extra,reply)=>{let result=write(&mut conn,&budget,&mut stats,&mut state_stats,&mut fingerprints,operations,inventory.as_ref().map(|i|(i,extra))).map(|()|inventory);worker_health.store(result.is_ok(),std::sync::atomic::Ordering::Relaxed);let _=reply.send(result);}
                    Job::Observations(values,reply)=>{
                        let result=unforced(&mut conn,|conn|state::write(conn,&budget,&mut state_stats,values));
                        // Without forced commits no later job would be durable: the worker ends and refuses them.
                        let ended=result.is_err();
                        let result=result.and_then(|saved|saved);
                        worker_health.store(result.is_ok(),std::sync::atomic::Ordering::Relaxed);let _=reply.send(result);
                        if ended {return;}
                    }
                    Job::Prune(ids,reply)=>{
                        let result=(||->Result<()>{let txn=conn.transaction()?;let mut next=stats;{let mut stored=txn.prepare_cached("SELECT length(CAST(body AS BLOB)) FROM operations WHERE id=?1")?;let mut delete=txn.prepare_cached("DELETE FROM operations WHERE id=?1")?;for id in ids{if recovery::protects(&txn,id)? {continue;}let id=id.to_string();let len:Option<i64>=stored.query_row([&id],|r|r.get(0)).optional()?;if let Some(len)=len{delete.execute([&id])?;next.0-=1;next.1-=len;}}}txn.commit()?;stats=next;Ok(())})();worker_health.store(result.is_ok(),std::sync::atomic::Ordering::Relaxed);let _=reply.send(result);
                    }
                    Job::Saved(request,reply)=>{let result=saved::apply(&conn,request);if result.is_err(){worker_health.store(false,std::sync::atomic::Ordering::Relaxed);}let _=reply.send(result);}
                    Job::LocalProfile(id,reply)=>{let result=local_profiles::read(&conn,&id);if result.is_err(){worker_health.store(false,std::sync::atomic::Ordering::Relaxed);}let _=reply.send(result);}
                    Job::UiSettings(request,reply)=>{
                        let read_only=request.read_only();
                        let result=(if read_only {Ok(())} else {guard_wal(&conn,&budget)}).map_err(|_|crate::model::ApiError::unavailable())
                            .and_then(|()|ui_settings::apply(&mut conn,request));
                        if result.as_ref().is_err_and(|e|e.status==503) {worker_health.store(false,std::sync::atomic::Ordering::Relaxed);}
                        else if !read_only && result.is_ok() {worker_health.store(true,std::sync::atomic::Ordering::Relaxed);}
                        let _=reply.send(result);
                    }
                    Job::Identities(request,reply)=>{
                        let read_only=request.read_only();
                        let result=(if read_only {Ok(())} else {guard_wal(&conn,&budget)}).and_then(|()|identities::apply(&mut conn,request));
                        if result.is_err() {worker_health.store(false,std::sync::atomic::Ordering::Relaxed);}
                        else if !read_only {worker_health.store(true,std::sync::atomic::Ordering::Relaxed);}
                        let _=reply.send(result);
                    }
                    Job::Battery(request,reply)=>{
                        let read_only=request.read_only();
                        let result=(if read_only {Ok(())} else {guard_wal(&conn,&budget)}).and_then(|()|battery_history::apply(&mut conn,battery_limit,&mut battery_rows,request));
                        if result.is_err() {worker_health.store(false,std::sync::atomic::Ordering::Relaxed);}
                        else if !read_only {worker_health.store(true,std::sync::atomic::Ordering::Relaxed);}
                        let _=reply.send(result);
                    }
                    Job::Shutdown(reply)=>{
                        // A committed WAL is durable even when a reader prevents truncation.
                        let result=conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").map_err(anyhow::Error::from);
                        let closed=conn.close().map_err(|(_,error)|anyhow::Error::from(error));
                        let _=reply.send(result.and(closed));return;
                    }
                }
            }
        })?;
        Ok((
            Self { tx, healthy },
            Loaded {
                inventory,
                operations,
                activation,
                restores,
                creations,
                saved: saved_networks,
                local_profiles: local_profile_rows,
            },
        ))
    }
    #[cfg(any(feature = "mqtt", feature = "zha"))]
    pub async fn discovery(
        &self,
        request: crate::mqtt_discovery::Request,
    ) -> Result<serde_json::Value> {
        let (tx, rx) = oneshot::channel();
        self.tx.try_send(Job::Discovery(request, tx))?;
        rx.await?
    }
    pub(crate) async fn formation(
        &self,
        change: crate::formation::Change,
    ) -> crate::model::ApiResult<crate::formation::Outcome> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .try_send(Job::Formation(change, tx))
            .map_err(|_| crate::model::ApiError::unavailable())?;
        rx.await
            .map_err(|_| crate::model::ApiError::unavailable())?
    }
    pub(crate) async fn recovery(
        &self,
        change: crate::recovery::Change,
    ) -> crate::model::ApiResult<crate::recovery::Outcome> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .try_send(Job::Recovery(change, tx))
            .map_err(|_| crate::model::ApiError::unavailable())?;
        rx.await
            .map_err(|_| crate::model::ApiError::unavailable())?
    }
    pub async fn inventory(&self, value: Inventory) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.tx.try_send(Job::Inventory(value, tx))?;
        rx.await?
    }
    pub(crate) async fn configuration(&self, config: &crate::config::Config) -> Result<i64> {
        let document = toml::to_string(config)?;
        anyhow::ensure!(
            document.len() <= crate::configuration::SOURCE_BYTES,
            "configuration exceeds storage bound"
        );
        let (tx, rx) = oneshot::channel();
        self.tx.try_send(Job::Configuration(
            document,
            crate::configuration::fingerprint(config),
            tx,
        ))?;
        rx.await?
    }
    pub(crate) async fn capacity(
        &self,
        inventory: Inventory,
    ) -> Result<Vec<crate::configuration::Issue>> {
        let (tx, rx) = oneshot::channel();
        self.tx.try_send(Job::Capacity(Box::new(inventory), tx))?;
        rx.await?
    }
    pub(crate) async fn activation(&self, change: activation::Change) -> Result<serde_json::Value> {
        self.activation_owned(change)
            .await
            .map(|applied| applied.value)
    }
    async fn activation_owned(&self, change: activation::Change) -> Result<activation::Applied> {
        let (tx, rx) = oneshot::channel();
        self.tx.try_send(Job::Activation(change, tx))?;
        rx.await?
    }
    /// Return the same prepared inventory only after activation is durable.
    pub(crate) async fn finish_activation(
        &self,
        operations: Vec<Operation>,
        inventory: Inventory,
        removal: Option<activation::Removal>,
    ) -> Result<Inventory> {
        self.activation_owned(activation::Change::Finish {
            operations,
            inventory: Some(Box::new(inventory)),
            removal,
        })
        .await?
        .inventory
        .map(|value| *value)
        .ok_or_else(|| anyhow::anyhow!("activation inventory missing"))
    }
    pub(crate) async fn previous_configuration(&self) -> Result<Option<serde_json::Value>> {
        let (tx, rx) = oneshot::channel();
        self.tx.try_send(Job::PreviousConfiguration(tx))?;
        rx.await?
    }
    pub(crate) async fn artifact(
        &self,
        request: crate::artifacts::Request,
    ) -> crate::model::ApiResult<Option<crate::artifacts::Metadata>> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .try_send(Job::Artifact(request, tx))
            .map_err(|_| crate::model::ApiError::unavailable())?;
        rx.await
            .map_err(|_| crate::model::ApiError::unavailable())?
    }
    pub(crate) async fn catalog(
        &self,
        request: crate::catalog_install::Request,
    ) -> crate::model::ApiResult<serde_json::Value> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .try_send(Job::Catalog(request, tx))
            .map_err(|_| crate::model::ApiError::unavailable())?;
        rx.await
            .map_err(|_| crate::model::ApiError::unavailable())?
    }
    pub(crate) async fn catalog_selection(
        &self,
        request: crate::catalog_selection::Request,
    ) -> crate::model::ApiResult<serde_json::Value> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .try_send(Job::CatalogSelection(request, tx))
            .map_err(|_| crate::model::ApiError::unavailable())?;
        rx.await
            .map_err(|_| crate::model::ApiError::unavailable())?
    }
    pub(crate) fn abandon_catalog(&self, id: uuid::Uuid) {
        let (tx, _) = oneshot::channel();
        let _ = self.tx.try_send(Job::Catalog(
            crate::catalog_install::Request::Abandon(id),
            tx,
        ));
    }
    pub(crate) fn abandon_artifact(&self, id: uuid::Uuid) {
        let (tx, _) = oneshot::channel();
        // No detached task or unbounded cancellation queue. A full queue leaves
        // the reservation charged until its expiry or startup recovery.
        let _ = self
            .tx
            .try_send(Job::Artifact(crate::artifacts::Request::Abandon(id), tx));
    }
    pub async fn observations(
        &self,
        values: Vec<(String, crate::model::Observation)>,
    ) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.tx.try_send(Job::Observations(values, tx))?;
        rx.await?
    }
    /// One retained operation's row; an error when it is missing.
    pub(crate) async fn operation_record(&self, id: uuid::Uuid) -> Result<StoredOperation> {
        let (tx, rx) = oneshot::channel();
        self.tx.try_send(Job::OperationRecord(id, tx))?;
        rx.await?
    }
    /// The stored operation a principal's request ID admitted, if any.
    pub(crate) async fn operation_request(
        &self,
        principal: &str,
        request: uuid::Uuid,
    ) -> Result<StoredRequest> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .try_send(Job::OperationRequest(principal.to_owned(), request, tx))?;
        rx.await?
    }
    /// Stored operations after `after` in ID order, of one principal when named: at most
    /// [`PAGE_ROWS`] rows and [`PAGE_BYTES`] of bodies, and at least one row while any is left.
    pub(crate) async fn operation_page(
        &self,
        after: Option<uuid::Uuid>,
        principal: Option<String>,
    ) -> Result<Vec<StoredOperation>> {
        let (tx, rx) = oneshot::channel();
        self.tx.try_send(Job::OperationPage(after, principal, tx))?;
        rx.await?
    }
    pub async fn operation(&self, value: Operation) -> Result<()> {
        self.operations(vec![value]).await
    }
    pub async fn operations(&self, values: Vec<Operation>) -> Result<()> {
        self.commit(values, None).await
    }
    pub async fn commit(&self, values: Vec<Operation>, inventory: Option<Inventory>) -> Result<()> {
        self.commit_owned(values, inventory, None).await.map(|_| ())
    }
    async fn commit_owned(
        &self,
        values: Vec<Operation>,
        inventory: Option<Inventory>,
        extra: Option<Extra>,
    ) -> Result<Option<Inventory>> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .try_send(Job::Operations(values, inventory, extra, tx))?;
        rx.await?
    }
    /// Transfer the candidate through storage without cloning it for the worker.
    /// The caller keeps its prior inventory until this durable result succeeds.
    pub(crate) async fn commit_inventory(
        &self,
        values: Vec<Operation>,
        inventory: Inventory,
    ) -> Result<Inventory> {
        self.commit_owned(values, Some(inventory), None)
            .await?
            .ok_or_else(|| anyhow::anyhow!("committed inventory missing"))
    }
    /// [`Store::commit_inventory`] plus the caller's [`Extra`] statements in the same
    /// transaction.
    pub(crate) async fn commit_inventory_with(
        &self,
        values: Vec<Operation>,
        inventory: Inventory,
        extra: Extra,
    ) -> Result<Inventory> {
        self.commit_owned(values, Some(inventory), Some(extra))
            .await?
            .ok_or_else(|| anyhow::anyhow!("committed inventory missing"))
    }
    /// Store queued first readings of a day; returns how many the history quota skipped.
    pub(crate) async fn record_battery(
        &self,
        samples: Vec<crate::battery::Pending>,
    ) -> Result<usize> {
        let (tx, rx) = oneshot::channel();
        let request = battery_history::Request::Record(samples);
        self.tx.try_send(Job::Battery(request, tx))?;
        match rx.await?? {
            battery_history::Reply::Recorded(skipped) => Ok(skipped),
            _ => anyhow::bail!("unexpected battery history reply"),
        }
    }
    /// Delete removed devices' battery history without waiting. A full queue or a failure
    /// leaves rows that the next startup deletes with other records of absent devices.
    pub(crate) fn forget_battery(&self, resources: Vec<uuid::Uuid>) {
        if resources.is_empty() {
            return;
        }
        let (tx, _) = oneshot::channel();
        let request = battery_history::Request::Forget(resources);
        let _ = self.tx.try_send(Job::Battery(request, tx));
    }
    /// Estimate each device from its battery history in bounded storage jobs, so other
    /// storage work runs between them. Results follow the order of `resources`.
    pub(crate) async fn battery_estimates(
        &self,
        resources: Vec<uuid::Uuid>,
        today: i32,
    ) -> Result<Vec<(uuid::Uuid, crate::battery::Estimate)>> {
        let mut estimates = Vec::with_capacity(resources.len());
        for chunk in resources.chunks(battery_history::CHUNK) {
            let (tx, rx) = oneshot::channel();
            let request = battery_history::Request::Estimate {
                resources: chunk.to_vec(),
                today,
            };
            self.tx.try_send(Job::Battery(request, tx))?;
            let battery_history::Reply::Estimates(values) = rx.await?? else {
                anyhow::bail!("unexpected battery history reply");
            };
            anyhow::ensure!(values.len() == chunk.len(), "incomplete estimate");
            estimates.extend(chunk.iter().copied().zip(values));
        }
        Ok(estimates)
    }
    /// Every external identity imported for a network.
    #[cfg(feature = "mqtt")]
    pub(crate) async fn identities(&self, network: uuid::Uuid) -> Result<Vec<identities::Stored>> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .try_send(Job::Identities(identities::Request::Read(network), tx))?;
        match rx.await?? {
            identities::Reply::Rows(rows) => Ok(rows),
            _ => anyhow::bail!("unexpected identity reply"),
        }
    }
    /// External identity rows stored in total.
    pub(crate) async fn identity_rows(&self) -> Result<i64> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .try_send(Job::Identities(identities::Request::Count, tx))?;
        match rx.await?? {
            identities::Reply::Count(count) => Ok(count),
            _ => anyhow::bail!("unexpected identity reply"),
        }
    }
    /// Delete a removed network's external identities without waiting. A full queue or a
    /// failure leaves rows that the next startup deletes with other absent networks' rows.
    pub(crate) fn forget_identities(&self, network: uuid::Uuid) {
        let (tx, _) = oneshot::channel();
        let _ = self
            .tx
            .try_send(Job::Identities(identities::Request::Remove(network), tx));
    }
    /// Read one local profile with its source.
    pub(crate) async fn local_profile(&self, id: String) -> Result<Option<local_profiles::Record>> {
        let (tx, rx) = oneshot::channel();
        self.tx.try_send(Job::LocalProfile(id, tx))?;
        rx.await?
    }
    /// Read or replace one principal's web UI settings.
    pub(crate) async fn ui_settings(
        &self,
        request: ui_settings::Request,
    ) -> crate::model::ApiResult<crate::ui_settings::Stored> {
        let (tx, rx) = oneshot::channel();
        self.tx
            .try_send(Job::UiSettings(request, tx))
            .map_err(|_| crate::model::ApiError::unavailable())?;
        rx.await
            .map_err(|_| crate::model::ApiError::unavailable())?
    }
    /// Read saved networks.
    pub(crate) async fn saved(&self, request: saved::Request) -> Result<saved::Reply> {
        let (tx, rx) = oneshot::channel();
        self.tx.try_send(Job::Saved(request, tx))?;
        rx.await?
    }
    pub async fn shutdown(&self) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.tx.try_send(Job::Shutdown(tx))?;
        rx.await?
    }
    pub fn is_healthy(&self) -> bool {
        self.healthy.load(std::sync::atomic::Ordering::Relaxed)
    }
    pub async fn prune(&self, ids: Vec<uuid::Uuid>) -> Result<()> {
        let (tx, rx) = oneshot::channel();
        self.tx.try_send(Job::Prune(ids, tx))?;
        rx.await?
    }
}
/// Run `work` with commits that are not forced to flash (`synchronous=NORMAL`), for replaceable
/// readings: the system writes them back by itself, usually within a minute, and the next
/// forced commit takes them along. A power cut loses the ones not yet written, never a forced
/// commit or the database's consistency. The outer error says that the connection could not
/// change its setting; it is then not known to force the commits that follow.
fn unforced<T>(
    conn: &mut Connection,
    work: impl FnOnce(&mut Connection) -> Result<T>,
) -> Result<Result<T>> {
    conn.execute_batch("PRAGMA synchronous=NORMAL")?;
    let result = work(conn);
    conn.execute_batch("PRAGMA synchronous=FULL")?;
    Ok(result)
}
/// Columns of [`StoredOperation`]; callers add the condition.
const STORED: &str = "SELECT id,principal,hash,json_extract(body,'$.target.kind'),json_extract(body,'$.target.id'),body FROM operations";
fn stored_operation(r: &rusqlite::Row<'_>) -> rusqlite::Result<StoredOperation> {
    let id: String = r.get(0)?;
    Ok(StoredOperation {
        id: id.parse().map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
        })?,
        principal: r.get(1)?,
        hash: r.get(2)?,
        target: crate::model::Target {
            kind: r.get(3)?,
            id: r.get(4)?,
        },
        body: r.get::<_, String>(5)?.into_bytes().into_boxed_slice(),
    })
}
struct Budget {
    state_count: i64,
    operation_count: i64,
    operation_bytes: i64,
    wal_bytes: u64,
    wal_path: std::path::PathBuf,
}
impl Budget {
    const FILE_LIMIT: i64 = 1024 * 1024 * 1024;
    fn new(dir: &Path) -> Self {
        Self {
            state_count: crate::config::DEVICE_LIMIT as i64 * 256,
            operation_count: 50000,
            operation_bytes: 128 * 1024 * 1024,
            wal_bytes: 32 * 1024 * 1024,
            wal_path: dir.join("zeesm.sqlite-wal"),
        }
    }
}
fn guard_wal(conn: &Connection, budget: &Budget) -> Result<()> {
    if std::fs::metadata(&budget.wal_path).is_ok_and(|m| m.len() > budget.wal_bytes) {
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
        if std::fs::metadata(&budget.wal_path).is_ok_and(|m| m.len() > budget.wal_bytes) {
            anyhow::bail!("WAL pressure prevents durable admission");
        }
    }
    Ok(())
}
fn write(
    conn: &mut Connection,
    budget: &Budget,
    stats: &mut (i64, i64),
    state_stats: &mut (i64, i64),
    fingerprints: &mut Option<entries::Fingerprints>,
    operations: Vec<Operation>,
    inventory: Option<(&Inventory, Option<Extra>)>,
) -> Result<()> {
    guard_wal(conn, budget)?;
    let txn = conn.transaction()?;
    let full_inventory = inventory.is_some();
    let (inventory, extra) = inventory.map_or((None, None), |(i, e)| (Some(i), e));
    let result = write_rows_with(&txn, budget, *stats, operations, inventory, fingerprints)
        .and_then(|next| {
            if let Some(extra) = extra {
                extra(&txn)?;
            }
            txn.commit()?;
            Ok(next)
        });
    // A rolled-back transaction leaves rows the fingerprints may no longer describe.
    let next = result.inspect_err(|_| *fingerprints = None)?;
    *stats = next;
    if full_inventory {
        *state_stats = (0, 0);
    }
    Ok(())
}
/// Operations plus, when given, a full inventory rewrite (callers that keep no fingerprints).
fn write_rows(
    txn: &Connection,
    budget: &Budget,
    stats: (i64, i64),
    operations: Vec<Operation>,
    inventory: Option<&Inventory>,
) -> Result<(i64, i64)> {
    write_rows_with(txn, budget, stats, operations, inventory, &mut None)
}
fn write_rows_with(
    txn: &Connection,
    budget: &Budget,
    stats: (i64, i64),
    operations: Vec<Operation>,
    inventory: Option<&Inventory>,
    fingerprints: &mut Option<entries::Fingerprints>,
) -> Result<(i64, i64)> {
    recovery::guard_commit(txn, &operations, inventory)?;
    formation::guard_commit(txn, &operations, inventory)?;
    let mut next = stats;
    // Every operation write runs these: cached, they are parsed once per connection.
    let mut stored =
        txn.prepare_cached("SELECT length(CAST(body AS BLOB)) FROM operations WHERE id=?1")?;
    let mut upsert = txn.prepare_cached("INSERT INTO operations VALUES(?1,?2,?3,?4,?5) ON CONFLICT(id) DO UPDATE SET body=excluded.body")?;
    for op in operations {
        let body = encode(&op, 256 * 1024)?;
        let id = op.operation_id.to_string();
        let old: Option<i64> = stored.query_row([&id], |r| r.get(0)).optional()?;
        if old.is_none() {
            next.0 += 1;
        }
        next.1 = next.1.saturating_sub(old.unwrap_or(0)) + body.len() as i64;
        if next.0 > budget.operation_count || next.1 > budget.operation_bytes {
            anyhow::bail!("operation retention quota reached");
        }
        upsert.execute(params![
            id,
            op.principal_id,
            op.request_id.to_string(),
            op.request_hash,
            body
        ])?;
    }
    if let Some(value) = inventory {
        // Changed state entries are rewritten, so the observation overlay is folded in.
        entries::write_inventory(txn, value, budget.operation_bytes as usize, fingerprints)?;
        txn.prepare_cached("DELETE FROM observation_deltas")?
            .execute([])?;
    }
    Ok(next)
}

fn encode(value: &impl serde::Serialize, limit: usize) -> Result<String> {
    struct Bounded {
        bytes: Vec<u8>,
        limit: usize,
    }
    impl std::io::Write for Bounded {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
                return Err(std::io::Error::other(
                    "stored record exceeds its byte limit",
                ));
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut output = Bounded {
        bytes: Vec::new(),
        limit,
    };
    serde_json::to_writer(&mut output, value)?;
    Ok(String::from_utf8(output.bytes)?)
}

#[cfg(test)]
mod operation_row_tests {
    use super::*;
    use serde_json::json;

    fn operation(n: u128, principal: &str, result: &str) -> Operation {
        let at = "2026-10-13T00:00:00Z";
        let mut op: Operation = serde_json::from_value(json!({
            "operation_id":uuid::Uuid::from_u128(n),"request_id":uuid::Uuid::new_v4(),
            "target":{"kind":"network","id":uuid::Uuid::from_u128(1000 + n)},"action":"switch.set",
            "status":if n.is_multiple_of(2) {"succeeded"} else {"failed"},"created_at":at,"updated_at":at,
            "deadline":at,"evidence":[],"result":result}))
        .unwrap();
        op.principal_id = principal.into();
        op.request_hash = format!("{n:064x}");
        op
    }
    async fn pages(store: &Store, principal: Option<&str>) -> Vec<Vec<uuid::Uuid>> {
        let (mut pages, mut after) = (vec![], None);
        loop {
            let page = store
                .operation_page(after, principal.map(String::from))
                .await
                .unwrap();
            let Some(last) = page.last() else {
                return pages;
            };
            after = Some(last.id);
            pages.push(page.iter().map(|row| row.id).collect());
        }
    }

    #[tokio::test]
    async fn stored_rows_answer_requests_reads_and_history_pages() {
        let temporary = tempfile::tempdir().unwrap();
        let (store, _) = Store::open(temporary.path()).unwrap();
        // Five large bodies first, then 40 small ones; every eighth belongs to `operator`.
        let large = "x".repeat(250_000);
        let operations = (1..=45u128)
            .map(|n| {
                let principal = if n % 8 == 0 { "operator" } else { "admin" };
                operation(n, principal, if n <= 5 { &large } else { "" })
            })
            .collect::<Vec<_>>();
        store.operations(operations.clone()).await.unwrap();
        let own = &operations[15];
        assert_eq!(own.principal_id, "operator");
        assert_eq!(
            store
                .operation_request("operator", own.request_id)
                .await
                .unwrap(),
            Some((
                own.operation_id,
                own.request_hash.clone(),
                own.status.clone()
            ))
        );
        // Request IDs belong to their principal.
        assert_eq!(
            store
                .operation_request("admin", own.request_id)
                .await
                .unwrap(),
            None
        );
        let row = store.operation_record(own.operation_id).await.unwrap();
        assert_eq!(
            (
                row.id,
                row.principal.as_str(),
                row.hash.as_str(),
                &row.target
            ),
            (
                own.operation_id,
                "operator",
                own.request_hash.as_str(),
                &own.target
            )
        );
        let body: Operation = serde_json::from_slice(&row.body).unwrap();
        assert_eq!(body.request_id, own.request_id);
        // Pages follow ID order; the four 250 KB bodies that fit in 1 MiB come first, then at
        // most 32 rows each.
        let all = pages(&store, None).await;
        assert_eq!(all.iter().map(Vec::len).collect::<Vec<_>>(), [4, 32, 9]);
        assert_eq!(
            all.concat(),
            (1..=45u128).map(uuid::Uuid::from_u128).collect::<Vec<_>>()
        );
        // One principal's pages hold only its rows.
        assert_eq!(
            pages(&store, Some("operator")).await.concat(),
            (1..=5u128)
                .map(|k| uuid::Uuid::from_u128(k * 8))
                .collect::<Vec<_>>()
        );
        // A missing row of an operation the index names is a storage fault.
        assert!(store.is_healthy());
        assert!(
            store
                .operation_record(uuid::Uuid::from_u128(99))
                .await
                .is_err()
        );
        assert!(!store.is_healthy());
        store.shutdown().await.unwrap();
    }
}

#[cfg(test)]
mod unforced_tests {
    use super::*;

    /// SQLite's `synchronous` level: 1 is NORMAL, 2 is FULL.
    fn level(conn: &Connection) -> i64 {
        conn.pragma_query_value(None, "synchronous", |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn only_the_work_itself_commits_unforced() {
        let temporary = tempfile::tempdir().unwrap();
        let mut conn = Connection::open(temporary.path().join("unforced.sqlite")).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; CREATE TABLE rows(x INTEGER UNIQUE);",
        )
        .unwrap();
        let insert = |conn: &mut Connection, x: i64| -> Result<i64> {
            let txn = conn.transaction()?;
            txn.execute("INSERT INTO rows VALUES(?1)", [x])?;
            let level = level(&txn);
            txn.commit()?;
            Ok(level)
        };
        assert_eq!(unforced(&mut conn, |c| insert(c, 1)).unwrap().unwrap(), 1);
        assert_eq!(level(&conn), 2);
        // A refused write rolls back, and the commits after it are forced all the same.
        assert!(unforced(&mut conn, |c| insert(c, 1)).unwrap().is_err());
        assert_eq!(level(&conn), 2);
        assert_eq!(insert(&mut conn, 2).unwrap(), 2);
    }

    #[test]
    fn a_connection_that_cannot_force_commits_again_is_reported() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA synchronous=FULL").unwrap();
        // SQLite refuses to change the level inside a transaction.
        let left_open = unforced(&mut conn, |c| Ok(c.execute_batch("BEGIN")?));
        assert!(left_open.is_err());
        assert_eq!(level(&conn), 1);
    }
}

#[cfg(test)]
mod commit_extra_tests {
    use super::*;

    #[test]
    fn pages_read_once_are_released_from_the_cache() {
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().join("cache.sqlite");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE rows(body BLOB NOT NULL)")
            .unwrap();
        for _ in 0..4000 {
            conn.execute("INSERT INTO rows VALUES(zeroblob(1024))", [])
                .unwrap();
        }
        drop(conn);
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA cache_size=-8192").unwrap();
        let bytes: i64 = conn
            .query_row("SELECT sum(length(body)) FROM rows", [], |r| r.get(0))
            .unwrap();
        assert_eq!(bytes, 4000 * 1024);
        let loaded = cache_used(&conn);
        assert!(loaded > 2 * 1024 * 1024, "{loaded}");
        conn.execute_batch("PRAGMA shrink_memory").unwrap();
        let kept = cache_used(&conn);
        assert!(kept < loaded / 8, "{kept} of {loaded}");
    }

    #[tokio::test]
    async fn extra_statements_commit_with_the_inventory_or_roll_it_back() {
        let temporary = tempfile::tempdir().unwrap();
        let (store, _) = Store::open(temporary.path()).unwrap();
        let revision = |value: &str| Inventory {
            catalog_revision: value.into(),
            ..Default::default()
        };
        store
            .commit_inventory_with(
                vec![],
                revision("r1"),
                Box::new(|txn| {
                    txn.execute_batch(
                        "CREATE TABLE extra_probe(x INTEGER); INSERT INTO extra_probe VALUES(1);",
                    )?;
                    Ok(())
                }),
            )
            .await
            .unwrap();
        // A failing extra statement takes the inventory change with it.
        let failed = store
            .commit_inventory_with(
                vec![],
                revision("r2"),
                Box::new(|txn| {
                    txn.execute("INSERT INTO extra_probe VALUES(2)", [])?;
                    anyhow::bail!("refused")
                }),
            )
            .await;
        assert!(failed.is_err());
        let stored = |conn: &Connection| {
            let text = entries::read(conn, usize::MAX).unwrap().unwrap().0;
            serde_json::from_str::<Inventory>(&text)
                .unwrap()
                .catalog_revision
        };
        let path = temporary.path().join("zeesm.sqlite");
        let conn = Connection::open(&path).unwrap();
        assert_eq!(stored(&conn), "r1");
        let probes: i64 = conn
            .query_row("SELECT count(*) FROM extra_probe", [], |r| r.get(0))
            .unwrap();
        assert_eq!(probes, 1);
        // The rollback leaves no stale written-row caches: the next commit is stored whole.
        store
            .commit_inventory(vec![], revision("r3"))
            .await
            .unwrap();
        assert_eq!(stored(&conn), "r3");
        store.shutdown().await.unwrap();
    }

    #[tokio::test]
    async fn an_export_expired_by_network_removal_does_not_stop_the_next_start() {
        let temporary = tempfile::tempdir().unwrap();
        let (store, _) = Store::open(temporary.path()).unwrap();
        store.shutdown().await.unwrap();
        let path = temporary.path().join("zeesm.sqlite");
        let id = uuid::Uuid::new_v4().to_string();
        let created = chrono::Utc::now().timestamp() - 60;
        {
            let conn = Connection::open(&path).unwrap();
            // As network removal wrote it before its expiry kept a valid lifetime.
            conn.execute(
                "INSERT INTO artifacts VALUES(?1,'backup_export','admin',100,?2,?3,0,1)",
                params![id, "ab".repeat(32), created],
            )
            .unwrap();
        }
        let blob = temporary
            .path()
            .join("artifacts")
            .join(format!("{id}.blob"));
        std::fs::create_dir_all(blob.parent().unwrap()).unwrap();
        std::fs::write(&blob, [0u8; 100]).unwrap();
        // The next start accepts the row as already expired and its cleanup deletes it.
        let (store, _) = Store::open(temporary.path()).unwrap();
        let conn = Connection::open(&path).unwrap();
        let rows: i64 = conn
            .query_row("SELECT count(*) FROM artifacts WHERE id=?1", [&id], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(rows, 0);
        assert!(!blob.exists());
        store.shutdown().await.unwrap();
    }
}
