//! Side-effect-free configuration parsing and candidate review.
use crate::{config::Config, model::*, permissions::Policy};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const SOURCE_BYTES: usize = 64 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// A TOML draft, or `configuration`: the same settings as JSON, as the form edits them.
    #[serde(default)]
    pub document: Option<String>,
    #[serde(default)]
    pub configuration: Option<Value>,
    pub base_fingerprint: Option<String>,
    pub base_revision: Option<String>,
}
pub(crate) struct Record {
    pub revision: i64,
    pub fingerprint: String,
    pub document: String,
}
impl Record {
    pub fn decode(&self) -> anyhow::Result<Config> {
        anyhow::ensure!(
            self.revision > 0 && self.document.len() <= SOURCE_BYTES,
            "invalid stored configuration record; preserve data for recovery"
        );
        // Historical settings need not enable features present in this binary.
        // Reading history never opens referenced files or activates connectors.
        let config: Config = toml::from_str(&self.document).map_err(|_| {
            anyhow::anyhow!("invalid stored configuration document; preserve data for recovery")
        })?;
        anyhow::ensure!(
            fingerprint(&config) == self.fingerprint
                || legacy_fingerprints(&config).contains(&self.fingerprint),
            "stored configuration fingerprint mismatch; preserve data for recovery"
        );
        Ok(config)
    }
}
/// Fingerprints that earlier builds computed for the same settings, so a record they stored
/// still loads after an upgrade; the next commit stores the current fingerprint. Each entry is
/// the serialization of one removed setting: builds before the resource profile's removal
/// wrote `resource_profile` right after `schema_version`.
fn legacy_fingerprints(config: &Config) -> Vec<String> {
    let current = serde_json::to_string(config).expect("configuration is serializable");
    let anchor = format!("\"schema_version\":{},", config.schema_version);
    let Some(at) = current.find(&anchor).map(|at| at + anchor.len()) else {
        return vec![];
    };
    let profile =
        serde_json::to_string(config.legacy_resource_profile()).expect("a string is serializable");
    let legacy = format!(
        "{}\"resource_profile\":{profile},{}",
        &current[..at],
        &current[at..]
    );
    vec![hex::encode(Sha256::digest(legacy.as_bytes()))]
}
#[derive(Serialize)]
pub struct Issue {
    pub code: &'static str,
    pub path: String,
    pub message: String,
    pub line: Option<usize>,
    pub column: Option<usize>,
}
impl Issue {
    pub(crate) fn new(code: &'static str, path: &str, message: &str) -> Self {
        Self {
            code,
            path: path.into(),
            message: message.into(),
            line: None,
            column: None,
        }
    }
}
pub fn parse(source: &str) -> Result<Config, Issue> {
    check(decode(source)?)
}
/// Read a TOML draft into typed settings without checking their values.
pub fn decode(source: &str) -> Result<Config, Issue> {
    if source.len() > SOURCE_BYTES {
        return Err(Issue::new(
            "source_limit",
            "",
            "Configuration exceeds 64 KiB of UTF-8 text.",
        ));
    }
    let config: Config = toml::from_str(source).map_err(|error: toml::de::Error| {
        // Parser messages can include an unrecognized key or a secret-bearing
        // source line. Return its location, never its source snippet or value.
        let mut issue = Issue::new(
            "invalid_document",
            "",
            "Invalid TOML, unknown field, or wrong field type.",
        );
        if let Some(span) = error.span() {
            let mut boundary = span.start.min(source.len());
            while !source.is_char_boundary(boundary) {
                boundary -= 1;
            }
            let prefix = &source[..boundary];
            issue.line = Some(prefix.bytes().filter(|b| *b == b'\n').count() + 1);
            issue.column = Some(prefix.rsplit('\n').next().unwrap_or("").chars().count() + 1);
        }
        issue
    })?;
    Ok(config)
}
/// Read the JSON form of a draft. Field names and types are the TOML ones.
pub fn decode_json(value: Value) -> Result<Config, Issue> {
    serde_json::from_value(value).map_err(|_| {
        // Like TOML errors, never echo the offending value back.
        Issue::new("invalid_document", "", "Unknown field or wrong field type.")
    })
}
/// The normalized TOML and JSON forms of a typed draft, so the form and the TOML
/// editor can switch over one draft. Only typed fields survive; comments do not.
pub fn draft(config: &Config) -> Option<Value> {
    let document = toml::to_string(config).ok()?;
    (document.len() <= SOURCE_BYTES).then(|| json!({"document":document,"configuration":config}))
}
/// Check typed settings with the same rules for every way a draft arrives.
pub fn check(config: Config) -> Result<Config, Issue> {
    config
        .validate()
        .map_err(|error| Issue::new("invalid_configuration", "", &error.to_string()))?;
    if toml::to_string(&config).map_or(true, |value| value.len() > SOURCE_BYTES) {
        return Err(Issue::new(
            "source_limit",
            "",
            "Normalized configuration exceeds 64 KiB.",
        ));
    }
    Ok(config)
}
pub fn authorize(policy: &Policy) -> ApiResult<()> {
    policy.require("read")?;
    policy.require("configuration.manage")?;
    if !policy.networks.is_empty() || !policy.resources.is_empty() {
        return Err(ApiError::new(
            403,
            "permission_denied",
            "global configuration authority required",
        ));
    }
    Ok(())
}
pub fn fingerprint(config: &Config) -> String {
    // Serialize typed defaults consistently; source comments/order are irrelevant.
    hex::encode(Sha256::digest(
        serde_json::to_vec(config).expect("configuration is serializable"),
    ))
}
pub fn view(config: &Config, revision: i64) -> ApiResult<Value> {
    Ok(
        json!({"revision":revision.to_string(),"configuration":config,"document":toml::to_string(config).map_err(|_|ApiError::unavailable())?,"fingerprint":fingerprint(config),"apply_available":false,"network_options":crate::network_configuration::options()}),
    )
}
/// Top-level settings and whether changing them restarts the gateway. Reviews and the
/// settings form both read this table, so they cannot disagree about activation.
pub const SECTIONS: &[(&str, bool)] = &[
    ("data_dir", true),
    ("development_catalog", true),
    ("catalog_repository", false),
    ("backup", false),
    ("ota", false),
    ("availability", false),
    ("device_setup", false),
    ("ui", false),
    ("mqtt", false),
    ("mcp", false),
    ("zha", false),
    ("host_stack", false),
];
pub const API_SETTINGS: &[(&str, bool)] = &[
    ("listen", true),
    ("tls", true),
    ("unix_socket", true),
    ("administrator_uid", true),
    ("unix_peers", true),
    ("plain_http", true),
    ("credentials", false),
    ("token_file", false),
];
fn change(changes: &mut Vec<Value>, path: String, old: &Value, new: &Value, restart: bool) {
    if old != new {
        changes.push(json!({"path":path,"activation":if restart {"restart"}else{"live"}}));
    }
}
pub(crate) fn review(
    current: &Config,
    revision: i64,
    candidate: Result<Config, Issue>,
    inventory: &Inventory,
    active_operations: usize,
) -> Value {
    let mut result = json!({"valid":false,"errors":[],"current_revision":revision.to_string(),"current_fingerprint":fingerprint(current),"candidate_fingerprint":null,"restart_required":false,"changes":[],"resource_estimate":null,"apply_available":false,"external_checks_performed":false,"activation_checks_complete":false});
    let candidate = match candidate {
        Ok(candidate) => candidate,
        Err(issue) => {
            result["errors"] = json!([issue]);
            return result;
        }
    };
    let old = json!(current);
    let new = json!(candidate);
    let mut changes = vec![];
    for &(key, restart) in SECTIONS {
        change(&mut changes, key.into(), &old[key], &new[key], restart);
    }
    for &(key, restart) in API_SETTINGS {
        change(
            &mut changes,
            format!("api.{key}"),
            &old["api"][key],
            &new["api"][key],
            restart,
        );
    }
    for network in &candidate.networks {
        let previous = current.networks.iter().find(|n| n.id == network.id);
        if let Some(previous) = previous {
            let mut old = json!(
                current
                    .resolved_network(previous)
                    .unwrap_or_else(|| previous.clone())
            );
            let mut new = json!(
                candidate
                    .resolved_network(network)
                    .unwrap_or_else(|| network.clone())
            );
            change(
                &mut changes,
                format!("networks.{}.name", network.id),
                &old["name"],
                &new["name"],
                false,
            );
            change(
                &mut changes,
                format!("networks.{}.autostart", network.id),
                &json!(previous.autostart),
                &json!(network.autostart),
                false,
            );
            old["coordinator_id"] = json!(previous.coordinator_id.unwrap_or(previous.id));
            new["coordinator_id"] = json!(network.coordinator_id.unwrap_or(network.id));
            change(
                &mut changes,
                format!("networks.{}.recovery", network.id),
                &json!(previous.recovery),
                &json!(network.recovery),
                false,
            );
            // The reconnection policy applies to the running supervisor without reattaching.
            for key in [
                "reconnect",
                "reconnect_limit_seconds",
                "backup_coordinator_id",
                "backup_takes_address",
            ] {
                change(
                    &mut changes,
                    format!("networks.{}.{key}", network.id),
                    &old[key],
                    &new[key],
                    false,
                );
                old.as_object_mut().unwrap().remove(key);
                new.as_object_mut().unwrap().remove(key);
            }
            old.as_object_mut().unwrap().remove("autostart");
            new.as_object_mut().unwrap().remove("autostart");
            old.as_object_mut().unwrap().remove("recovery");
            new.as_object_mut().unwrap().remove("recovery");
            old.as_object_mut().unwrap().remove("name");
            new.as_object_mut().unwrap().remove("name");
            // Log levels apply without reattaching the coordinator.
            change(
                &mut changes,
                format!("networks.{}.logging", network.id),
                &old["logging"],
                &new["logging"],
                false,
            );
            old.as_object_mut().unwrap().remove("logging");
            new.as_object_mut().unwrap().remove("logging");
            // Traffic statistics start and stop without reattaching the coordinator.
            change(
                &mut changes,
                format!("networks.{}.traffic_statistics", network.id),
                &old["traffic_statistics"],
                &new["traffic_statistics"],
                false,
            );
            old.as_object_mut().unwrap().remove("traffic_statistics");
            new.as_object_mut().unwrap().remove("traffic_statistics");
            change(
                &mut changes,
                format!("networks.{}", network.id),
                &old,
                &new,
                inventory
                    .networks
                    .get(&network.id)
                    .is_none_or(|n| n.state != "stopped"),
            );
        } else {
            changes.push(json!({"path":format!("networks.{}",network.id),"activation":"live"}));
        }
    }
    change(
        &mut changes,
        "coordinators".into(),
        &old["coordinators"],
        &new["coordinators"],
        false,
    );
    let mut issues =
        crate::network_configuration::assignment_issues(current, &candidate, inventory);
    for previous in &current.networks {
        if !candidate.networks.iter().any(|n| n.id == previous.id) {
            changes.push(json!({"path":format!("networks.{}",previous.id),"activation":"restart"}));
            // Removing a transport must never silently strand persistent device
            // state or pending work. Network retirement is a separate operation.
            if inventory.networks.contains_key(&previous.id)
                || inventory
                    .resources_with_removed()
                    .any(|r| r.network_id == previous.id)
                || inventory
                    .groups
                    .values()
                    .any(|g| g.network_id == previous.id)
                || inventory
                    .bindings
                    .values()
                    .any(|b| b.network_id == previous.id)
                || inventory
                    .scenes
                    .values()
                    .any(|s| s.network_id == previous.id)
            {
                issues.push(Issue::new(
                    "network_in_use",
                    &format!("networks.{}", previous.id),
                    "Retire the network's dependent records before removing its configuration.",
                ));
            }
        }
    }
    if changes.iter().any(|v| v["activation"] == "restart") && active_operations > 0 {
        issues.push(Issue::new(
            "accepted_work",
            "",
            "Wait for accepted operations to finish before changes requiring restart.",
        ));
    }
    result["valid"] = json!(issues.is_empty());
    result["errors"] = json!(issues);
    result["candidate_fingerprint"] = json!(fingerprint(&candidate));
    result["restart_required"] = json!(changes.iter().any(|v| v["activation"] == "restart"));
    result["changes"] = json!(changes);
    // Saved networks are counted by the caller, which reads them from storage.
    result["resource_estimate"] = json!({"configured_networks":candidate.networks.len(),"running_networks":inventory.networks.values().filter(|n|n.desired_state=="running").count(),"start_with_gateway":candidate.networks.iter().filter(|n|n.autostart).count(),"saved_networks":0,"saved_network_limit":crate::saved_networks::NETWORK_LIMIT,"registered_devices":inventory.resources.len(),"device_limit":candidate.device_limit(),"accepted_operations":active_operations,"operation_limit":1024,"io_threads":crate::config::RUNTIME_THREADS,"blocking_threads":crate::config::RUNTIME_THREADS});
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    fn record(source: &str, fingerprint: String) -> Record {
        Record {
            revision: 3,
            fingerprint,
            document: source.into(),
        }
    }
    #[test]
    fn records_from_builds_with_a_resource_profile_still_load() {
        let source = "schema_version = 1\nresource_profile = \"standard\"\ndata_dir = \"/data\"\n[api]\nlisten = \"127.0.0.1:8091\"\n";
        let config: Config = toml::from_str(source).unwrap();
        // Earlier builds serialized the profile right after the schema version, as their
        // stored documents list it.
        let current = serde_json::to_string(&config).unwrap();
        let legacy = current.replacen(
            "\"schema_version\":1,",
            "\"schema_version\":1,\"resource_profile\":\"standard\",",
            1,
        );
        assert!(
            legacy.contains("\"schema_version\":1,\"resource_profile\":\"standard\",\"data_dir\":")
        );
        let stored = hex::encode(Sha256::digest(legacy.as_bytes()));
        assert_eq!(
            record(source, stored).decode().unwrap().data_dir,
            config.data_dir
        );
        assert!(record(source, fingerprint(&config)).decode().is_ok());
        // Without a named profile those builds stored the default, compact.
        let unnamed = source.replace("resource_profile = \"standard\"\n", "");
        let stored = hex::encode(Sha256::digest(
            current
                .replacen(
                    "\"schema_version\":1,",
                    "\"schema_version\":1,\"resource_profile\":\"compact\",",
                    1,
                )
                .as_bytes(),
        ));
        assert!(record(&unnamed, stored).decode().is_ok());
        // Any other fingerprint is still a damaged record.
        let damaged = "0".repeat(64);
        assert!(record(source, damaged).decode().is_err());
        let edited = source.replace("/data", "/other");
        assert!(record(&edited, fingerprint(&config)).decode().is_err());
    }
}
