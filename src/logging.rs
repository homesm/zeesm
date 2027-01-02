//! Per-network log levels. Radio tasks run inside a `network` span; events in that span use
//! the network's configured level until it expires, everything else uses the daemon filter.
//! Verbose (debug/trace) output is limited per network, and radio events never carry
//! payload bytes, keys or credentials. [`ring`] keeps the recent lines for the logs API.
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::{
        RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Instant, SystemTime},
};
use tracing::{
    Metadata, Subscriber,
    field::{Field, Visit},
    level_filters::LevelFilter,
    span,
    subscriber::Interest,
};
use tracing_subscriber::{
    EnvFilter,
    layer::{Context, Filter},
    registry::LookupSpan,
};
use uuid::Uuid;

/// Debug/trace events admitted per network and second; excess events are dropped and counted.
pub const VERBOSE_PER_SECOND: u32 = 200;

#[path = "logging_ring.rs"]
pub mod ring;
pub use ring::Recent;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// `off`, `error`, `warn`, `info`, `debug` or `trace`.
    pub level: String,
    /// Required for `debug` and `trace`: verbose logging is temporary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}
impl Settings {
    pub fn validate(&self) -> anyhow::Result<()> {
        let level = parse(&self.level)?;
        let expiry = self
            .expires_at
            .as_deref()
            .map(chrono::DateTime::parse_from_rfc3339)
            .transpose()
            .map_err(|_| anyhow::anyhow!("logging.expires_at must be an RFC 3339 timestamp"))?;
        anyhow::ensure!(
            level < LevelFilter::DEBUG || expiry.is_some(),
            "debug and trace network logging require logging.expires_at"
        );
        Ok(())
    }
}
fn parse(value: &str) -> anyhow::Result<LevelFilter> {
    Ok(match value {
        "off" => LevelFilter::OFF,
        "error" => LevelFilter::ERROR,
        "warn" => LevelFilter::WARN,
        "info" => LevelFilter::INFO,
        "debug" => LevelFilter::DEBUG,
        "trace" => LevelFilter::TRACE,
        _ => anyhow::bail!("network logging level must be off, error, warn, info, debug or trace"),
    })
}

struct Level {
    filter: LevelFilter,
    expires: Option<SystemTime>,
    window: Instant,
    admitted: u32,
}
static LEVELS: RwLock<Option<HashMap<Uuid, std::sync::Mutex<Level>>>> = RwLock::new(None);
static DROPPED: AtomicU64 = AtomicU64::new(0);
/// Verbose events one network dropped since startup and when it last dropped one. One entry
/// per configured network that dropped any; written only when an event is dropped.
#[derive(Clone, Copy)]
struct Drops {
    count: u64,
    last: SystemTime,
}
static NETWORK_DROPS: std::sync::Mutex<Option<HashMap<Uuid, Drops>>> = std::sync::Mutex::new(None);

static DAEMON_LEVEL: std::sync::OnceLock<LevelFilter> = std::sync::OnceLock::new();
/// Record the daemon filter's most verbose level when logging starts.
pub fn set_daemon_level(level: LevelFilter) {
    let _ = DAEMON_LEVEL.set(level);
}
/// The level a network's lines are written at now: its own level until that expires, then the
/// daemon filter's; `None` when neither is known.
pub fn effective(settings: Option<&Settings>) -> Option<LevelFilter> {
    let own = settings.filter(|s| {
        s.expires_at
            .as_deref()
            .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok())
            .is_none_or(|e| SystemTime::from(e) > SystemTime::now())
    });
    match own {
        Some(settings) => parse(&settings.level).ok(),
        None => DAEMON_LEVEL.get().copied(),
    }
}
/// Replace every network's level; called at startup and after configuration activation.
pub fn configure<'a>(networks: impl Iterator<Item = (Uuid, Option<&'a Settings>)>) {
    let networks: Vec<_> = networks.collect();
    // Counts follow their network across level changes and end with its removal.
    if let Some(drops) = NETWORK_DROPS.lock().unwrap().as_mut() {
        drops.retain(|id, _| networks.iter().any(|(n, _)| n == id));
    }
    let levels = networks
        .into_iter()
        .filter_map(|(id, settings)| {
            let settings = settings?;
            let filter = parse(&settings.level).ok()?;
            let expires = settings
                .expires_at
                .as_deref()
                .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok())
                .map(SystemTime::from);
            Some((
                id,
                std::sync::Mutex::new(Level {
                    filter,
                    expires,
                    window: Instant::now(),
                    admitted: 0,
                }),
            ))
        })
        .collect::<HashMap<_, _>>();
    *LEVELS.write().unwrap() = (!levels.is_empty()).then_some(levels);
    tracing::callsite::rebuild_interest_cache();
}
/// Verbose events dropped by the per-network output limit since startup.
pub fn dropped() -> u64 {
    DROPPED.load(Ordering::Relaxed)
}
/// Verbose events `network` dropped by its limit since startup, with the time of the latest.
pub fn network_dropped(network: Uuid) -> (u64, Option<SystemTime>) {
    NETWORK_DROPS
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|drops| drops.get(&network))
        .map_or((0, None), |d| (d.count, Some(d.last)))
}
/// One network's log output for diagnostics: its configured level and expiry, whether that
/// level applies now, the verbose limit and what it dropped.
pub fn network(network: Uuid, settings: Option<&Settings>) -> serde_json::Value {
    let expires = settings.and_then(|s| s.expires_at.as_deref());
    let expired = expires
        .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok())
        .is_some_and(|e| SystemTime::from(e) <= SystemTime::now());
    let (count, last) = network_dropped(network);
    serde_json::json!({
        "level": settings.map(|s| s.level.as_str()),
        "expires_at": expires,
        "expired": expired,
        "verbose_limit_per_second": VERBOSE_PER_SECOND,
        "verbose_dropped": count.to_string(),
        "last_dropped_at": last.map(|t| chrono::DateTime::<chrono::Utc>::from(t)
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)),
    })
}
/// Recent-line retention and the verbose-event drop counter, for the runtime summary.
pub fn summary() -> serde_json::Value {
    let usage = ring::usage();
    serde_json::json!({
        "lines": usage.lines,
        "bytes": usage.bytes,
        "line_limit": ring::LINES,
        "byte_limit": ring::BYTES,
        "verbose_dropped": dropped().to_string(),
    })
}
/// The span that scopes a network's radio tasks.
pub fn span(network: Uuid) -> tracing::Span {
    tracing::error_span!("network", network = %network)
}
/// Spawn a task that keeps the current network span.
pub fn spawn<F>(future: F) -> tokio::task::JoinHandle<F::Output>
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    use tracing::Instrument;
    tokio::spawn(future.in_current_span())
}

struct NetworkId(Uuid);
struct Visitor(Option<Uuid>);
impl Visit for Visitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "network" {
            self.0 = format!("{value:?}").parse().ok();
        }
    }
}

pub struct NetworkFilter {
    pub default: EnvFilter,
}
/// `None` defers to the daemon filter: no level, an expired one, or no network scope.
fn decide(network: Uuid, metadata: &Metadata<'_>) -> Option<bool> {
    let guard = LEVELS.read().unwrap();
    let mut level = guard.as_ref()?.get(&network)?.lock().unwrap();
    if level.expires.is_some_and(|e| e <= SystemTime::now()) {
        return None;
    }
    if *metadata.level() > level.filter {
        return Some(false);
    }
    if *metadata.level() <= tracing::Level::INFO {
        return Some(true);
    }
    if level.window.elapsed().as_secs() >= 1 {
        level.window = Instant::now();
        level.admitted = 0;
    }
    if level.admitted >= VERBOSE_PER_SECOND {
        DROPPED.fetch_add(1, Ordering::Relaxed);
        let last = SystemTime::now();
        NETWORK_DROPS
            .lock()
            .unwrap()
            .get_or_insert_with(HashMap::new)
            .entry(network)
            .and_modify(|d| {
                d.count += 1;
                d.last = last;
            })
            .or_insert(Drops { count: 1, last });
        return Some(false);
    }
    level.admitted += 1;
    Some(true)
}
impl<S: Subscriber + for<'a> LookupSpan<'a>> Filter<S> for NetworkFilter {
    fn enabled(&self, metadata: &Metadata<'_>, cx: &Context<'_, S>) -> bool {
        if metadata.is_span() && metadata.name() == "network" && metadata.target() == module_path!()
        {
            return true;
        }
        if LEVELS.read().unwrap().is_some()
            && let Some(network) = cx.lookup_current().and_then(|span| {
                span.scope()
                    .find_map(|s| s.extensions().get::<NetworkId>().map(|n| n.0))
            })
            && let Some(decision) = decide(network, metadata)
        {
            return decision;
        }
        <EnvFilter as Filter<S>>::enabled(&self.default, metadata, cx)
    }
    fn callsite_enabled(&self, metadata: &'static Metadata<'static>) -> Interest {
        if LEVELS.read().unwrap().is_some() || (metadata.is_span() && metadata.name() == "network")
        {
            return Interest::sometimes();
        }
        <EnvFilter as Filter<S>>::callsite_enabled(&self.default, metadata)
    }
    fn max_level_hint(&self) -> Option<LevelFilter> {
        // Network levels change at runtime; the interest cache is rebuilt when they do.
        None
    }
    fn on_new_span(&self, attrs: &span::Attributes<'_>, id: &span::Id, ctx: Context<'_, S>) {
        if attrs.metadata().name() == "network" && attrs.metadata().target() == module_path!() {
            let mut visitor = Visitor(None);
            attrs.record(&mut visitor);
            if let (Some(network), Some(span)) = (visitor.0, ctx.span(id)) {
                span.extensions_mut().insert(NetworkId(network));
            }
        }
        <EnvFilter as Filter<S>>::on_new_span(&self.default, attrs, id, ctx)
    }
    fn on_record(&self, id: &span::Id, values: &span::Record<'_>, ctx: Context<'_, S>) {
        <EnvFilter as Filter<S>>::on_record(&self.default, id, values, ctx)
    }
    fn on_enter(&self, id: &span::Id, ctx: Context<'_, S>) {
        <EnvFilter as Filter<S>>::on_enter(&self.default, id, ctx)
    }
    fn on_exit(&self, id: &span::Id, ctx: Context<'_, S>) {
        <EnvFilter as Filter<S>>::on_exit(&self.default, id, ctx)
    }
    fn on_close(&self, id: span::Id, ctx: Context<'_, S>) {
        <EnvFilter as Filter<S>>::on_close(&self.default, id, ctx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_networks_own_level_applies_until_it_expires() {
        let at = |minutes: i64| {
            Some((chrono::Utc::now() + chrono::Duration::minutes(minutes)).to_rfc3339())
        };
        let own = |level: &str, expires_at| Settings {
            level: level.into(),
            expires_at,
        };
        assert_eq!(
            effective(Some(&own("debug", at(60)))),
            Some(LevelFilter::DEBUG)
        );
        assert_eq!(effective(Some(&own("off", None))), Some(LevelFilter::OFF));
        // An expired level is as if the network had none: the daemon filter's level applies.
        assert_eq!(effective(Some(&own("debug", at(-1)))), effective(None));
        assert_ne!(
            effective(Some(&own("debug", at(-1)))),
            Some(LevelFilter::DEBUG)
        );
    }
    #[test]
    fn verbose_levels_require_expiry_and_known_names() {
        let s = |level: &str, expires: Option<&str>| Settings {
            level: level.into(),
            expires_at: expires.map(String::from),
        };
        assert!(s("info", None).validate().is_ok());
        assert!(s("off", None).validate().is_ok());
        assert!(s("debug", None).validate().is_err());
        assert!(s("trace", Some("2026-10-05T00:00:00Z")).validate().is_ok());
        assert!(s("trace", Some("tomorrow")).validate().is_err());
        assert!(s("verbose", None).validate().is_err());
    }
    #[test]
    fn network_logging_survives_configuration_serialization() {
        let source = "schema_version=1\ndata_dir=\"/tmp/d\"\n[api]\nunix_socket=\"\"\nlisten=\"127.0.0.1:18999\"\n[[networks]]\nid=\"fdc49662-98a4-47ed-a3ed-8dbd045c3e2d\"\nname=\"n\"\nbackend=\"emulator\"\ntransport=\"tcp:127.0.0.1:1\"\nmode=\"attach\"\nlogging={level=\"debug\",expires_at=\"2026-10-04T18:10:01.021346192+00:00\"}\n";
        let config = crate::configuration::parse(source).ok().unwrap();
        let text = toml::to_string(&config).unwrap();
        let parsed = crate::configuration::parse(&text);
        assert!(
            parsed.is_ok(),
            "{text}\n{:?}",
            parsed.err().map(|i| serde_json::to_string(&i).unwrap())
        );
    }
}
