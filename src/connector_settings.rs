//! Typed connector editing and on-demand connector status, without a browser TOML parser.
use crate::config::{Config, Connector, Mcp, Mqtt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The connector sections a client may replace. The web UI switch and asset directory are
/// deliberately absent: a browser must not be able to turn off the page it is using.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub mqtt: Mqtt,
    pub mcp: Mcp,
    pub zha: Connector,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Draft {
    pub settings: Settings,
    pub base_revision: String,
    pub base_fingerprint: Option<String>,
}
pub fn candidate(
    current: &Config,
    settings: Settings,
) -> Result<Config, crate::configuration::Issue> {
    let mut candidate = current.clone();
    candidate.mqtt = settings.mqtt;
    candidate.mcp = settings.mcp;
    candidate.zha = settings.zha;
    // Reparse the serialized whole so connector edits pass the same validation as a document.
    let document = toml::to_string(&candidate).map_err(|_| {
        crate::configuration::Issue::new(
            "invalid_configuration",
            "",
            "Configuration cannot be serialized.",
        )
    })?;
    crate::configuration::parse(&document)
}
/// Argument shape for `configuration.connectors.set`; typed parsing then applies the
/// configuration's own value rules.
pub fn schema() -> Value {
    use crate::actions::{object, uuid_schema};
    let nullable = |schema: Value| json!({"oneOf":[schema,{"const":null}]});
    let text = |max: u64| json!({"type":"string","maxLength":max});
    let path = json!({"type":"string","minLength":1,"maxLength":4096});
    let excluded = json!({"type":"array","maxItems":64,"uniqueItems":true,"items":uuid_schema()});
    let identity = object(
        json!({"certificate_file":path,"private_key_file":path}),
        &["certificate_file", "private_key_file"],
    );
    let mqtt = object(
        json!({
            "enabled":{"type":"boolean"},"broker":text(260),"protocol":{"enum":["3.1.1","5"]},
            "client_id":text(64),"username":nullable(text(256)),"password_file":nullable(path.clone()),
            "tls":nullable(object(json!({"ca_file":path,"client_identity":nullable(identity)}),&["ca_file"])),
            "discovery":{"type":"boolean"},
            "base_topics":{"type":"object","properties":{},"additionalProperties":text(128)},
            "ota_updates":{"type":"boolean"},"excluded_networks":excluded,
            "discovery_prefix":{"type":"string","minLength":1,"maxLength":64},
            "retain_state":{"type":"boolean"},"destructive_requests":{"type":"boolean"},
            "health_interval_minutes":{"type":"integer","minimum":0,"maximum":crate::config::HEALTH_INTERVAL_LIMIT},
        }),
        &[],
    );
    let principal = object(
        json!({
            "subject":{"type":"string","minLength":1,"maxLength":256},
            "scopes":{"type":"array","maxItems":16,"uniqueItems":true,"items":text(64)},
            "networks":{"type":"array","maxItems":64,"uniqueItems":true,"items":uuid_schema()},
            "resources":{"type":"array","maxItems":4000,"uniqueItems":true,"items":uuid_schema()},
        }),
        &["subject", "scopes"],
    );
    let mcp = object(
        json!({
            "enabled":{"type":"boolean"},"resource":text(2048),"issuer":text(2048),"jwks_url":text(2048),
            "jwks_ca_file":nullable(path.clone()),
            "principals":{"type":"array","maxItems":64,"items":principal},"excluded_networks":excluded,
        }),
        &[],
    );
    let zha = object(
        json!({"enabled":{"type":"boolean"},"excluded_networks":excluded}),
        &[],
    );
    object(
        json!({"mqtt":mqtt,"mcp":mcp,"zha":zha}),
        &["mqtt", "mcp", "zha"],
    )
}
/// Whether a live change switched a connector off or shared fewer networks with it, so the
/// memory its sessions, routes and caches held can be handed back once they are gone.
pub fn released(before: &Config, after: &Config) -> bool {
    let fewer = |old: &[uuid::Uuid], new: &[uuid::Uuid]| new.iter().any(|id| !old.contains(id));
    before.ui.enabled && !after.ui.enabled
        || before.mqtt.enabled && !after.mqtt.enabled
        || before.mcp.enabled && !after.mcp.enabled
        || before.zha.enabled && !after.zha.enabled
        || fewer(
            &before.mqtt.excluded_networks,
            &after.mqtt.excluded_networks,
        )
        || fewer(&before.mcp.excluded_networks, &after.mcp.excluded_networks)
}
/// Return freed heap pages to the operating system after stopped connectors have dropped
/// their state. Aborted MQTT sessions are released by the runtime shortly after their
/// handles are aborted, so this waits (at most five seconds) until no more than `sessions`
/// remain, then lets their workers unwind before one trim. glibc keeps freed pages in its
/// arenas until asked; musl's allocator returns them itself, so there it only waits.
pub async fn release_memory(sessions: usize) {
    use std::time::Duration;
    #[cfg(feature = "mqtt")]
    {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while crate::mqtt::SESSIONS.load(std::sync::atomic::Ordering::Relaxed) > sessions
            && tokio::time::Instant::now() < deadline
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    #[cfg(not(feature = "mqtt"))]
    let _ = sessions;
    tokio::time::sleep(Duration::from_millis(500)).await;
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: malloc_trim has no preconditions; it only releases unused allocator pages.
        let _ = tokio::task::spawn_blocking(|| unsafe { libc::malloc_trim(0) }).await;
    }
}
/// Whether each connector is built in, switched on and serving right now. Read on request
/// from counters the connectors already keep; nothing is polled or probed.
pub fn status(config: &Config) -> Value {
    use std::sync::atomic::Ordering::Relaxed;
    let state = |compiled: bool, enabled: bool, live: bool| {
        if !compiled {
            "not_included"
        } else if !enabled {
            "off"
        } else if live {
            "live"
        } else {
            "starting"
        }
    };
    #[cfg(feature = "mqtt")]
    let (sessions, connected) = (
        crate::mqtt::SESSIONS.load(Relaxed),
        crate::mqtt::CONNECTED.load(Relaxed),
    );
    #[cfg(not(feature = "mqtt"))]
    let (sessions, connected) = (0, 0);
    let mqtt = if !cfg!(feature = "mqtt") || !config.mqtt.enabled {
        state(cfg!(feature = "mqtt"), config.mqtt.enabled, false)
    } else if config
        .networks
        .iter()
        .all(|n| config.mqtt.excluded_networks.contains(&n.id))
    {
        "idle"
    } else if connected == 0 {
        "connecting"
    } else if connected < sessions {
        "partial"
    } else {
        "live"
    };
    let streams = |index: usize| crate::api::STREAMS[index].load(Relaxed);
    json!({
        "api": {"state": "live", "clients": streams(0)},
        "ui": {"state": state(cfg!(feature = "ui"), config.ui.enabled, true)},
        "mqtt": {"state": mqtt, "sessions": sessions, "connected": connected},
        "mcp": {"state": state(cfg!(feature = "mcp"), config.mcp.enabled, true)},
        "zha": {"state": state(cfg!(feature = "zha"), config.zha.enabled, true), "clients": streams(1)},
    })
}

#[cfg(test)]
mod tests {
    use crate::config::Config;
    use uuid::Uuid;
    const A: &str = "7c0a7f43-2f55-4e4f-9d43-3f2b8a1c5e10";
    const B: &str = "fdc49662-98a4-47ed-a3ed-8dbd045c3e2d";
    fn config() -> Config {
        let network = |id: &str, port: u16| {
            format!(
                "[[networks]]\nid=\"{id}\"\nname=\"n\"\nbackend=\"emulator\"\ntransport=\"tcp:127.0.0.1:{port}\"\nmode=\"attach\"\n"
            )
        };
        toml::from_str(&format!(
            "data_dir=\"/tmp\"\n[mcp]\nenabled=true\nresource=\"http://127.0.0.1:1/mcp\"\nissuer=\"http://127.0.0.1:2/\"\njwks_url=\"http://127.0.0.1:2/k\"\nexcluded_networks=[\"{A}\"]\n[[mcp.principals]]\nsubject=\"all\"\nscopes=[\"read\"]\n[[mcp.principals]]\nsubject=\"only-a\"\nscopes=[\"read\"]\nnetworks=[\"{A}\"]\n{}{}",
            network(A, 1),
            network(B, 2)
        ))
        .unwrap()
    }
    #[test]
    fn exclusions_narrow_connector_grants_and_never_widen_an_empty_result() {
        let mut config = config();
        let (a, b) = (A.parse::<Uuid>().unwrap(), B.parse::<Uuid>().unwrap());
        let all =
            crate::permissions::Policy::resolve(&config, &config.mcp.principal("all")).unwrap();
        assert_eq!(all.networks, vec![b]);
        let only =
            crate::permissions::Policy::resolve(&config, &config.mcp.principal("only-a")).unwrap();
        assert_eq!(only.networks, vec![Uuid::nil()]);
        assert!(!only.network(a) && !only.network(b));
        config.mcp.excluded_networks.clear();
        assert!(
            crate::permissions::Policy::resolve(&config, &config.mcp.principal("all"))
                .unwrap()
                .networks
                .is_empty()
        );
        config.mqtt.enabled = true;
        config.mqtt.excluded_networks = vec![a, b];
        let mqtt = crate::permissions::Policy::resolve(&config, "mqtt").unwrap();
        assert_eq!(mqtt.networks, vec![Uuid::nil()]);
        assert_eq!(config.shared_networks(&[], &[a]), vec![a]);
    }
    #[test]
    fn memory_is_released_only_when_a_connector_stops_or_shares_less() {
        let on = config();
        let mut off = on.clone();
        off.mcp.enabled = false;
        assert!(super::released(&on, &off));
        assert!(!super::released(&off, &on));
        let mut fewer = on.clone();
        fewer.mcp.excluded_networks.push(B.parse().unwrap());
        assert!(super::released(&on, &fewer));
        let mut renamed = on.clone();
        renamed.mqtt.client_id = "other".into();
        assert!(!super::released(&on, &renamed));
    }
}
