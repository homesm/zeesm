//! Device state, bridge metadata and Home Assistant discovery publication with durable
//! ownership of every retained topic.
use super::*;

/// Planning context of one network's Home Assistant entities.
fn context<'a>(
    cache: &Cache,
    network: &'a str,
    base: &'a str,
    settings: &'a Settings,
) -> crate::mqtt_entities::Context<'a> {
    crate::mqtt_entities::Context {
        network,
        base,
        prefix: &settings.prefix,
        bridge: &settings.availability,
        ota_updates: settings.ota_updates,
        linkquality: cache.facts["backend_reports_lqi"] == true,
        health: settings.health.is_some(),
    }
}
/// The bridge device's name in Home Assistant: the network's name.
fn bridge_name(cache: &Cache) -> String {
    match cache.facts["network"]["name"].as_str() {
        Some(name) => format!("zeesm {name}"),
        None => "zeesm".into(),
    }
}
/// The gateway's Zigbee2MQTT-style `bridge/info`.
fn bridge_info(cache: &Cache, network: &Uuid, base: &str, settings: &Settings) -> Value {
    let n = &cache.facts["network"];
    let until = n["permit_join_until"]
        .as_str()
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
        .filter(|t| *t > chrono::Utc::now());
    let identity = &n["coordinator_identity"];
    let mut info = json!({"version":env!("CARGO_PKG_VERSION"),"implementation":"zeesm","network_id":network,
        "availability_topic":settings.availability,
        "supported_operations":crate::mqtt_management::SUPPORTED,
        "mqtt":{"version":settings.protocol},
        "coordinator":{"ieee_address":identity["coordinator_ieee"],"type":n["backend"],"meta":{"firmware":n["firmware"]}},
        "network":{"pan_id":identity["pan_id"],"extended_pan_id":identity["extended_pan_id"],"channel":n["channel"]},
        "permit_join":until.is_some(),"permit_join_end":until.map(|t| t.timestamp_millis()),
        "restart_required":false,
        "config":{"mqtt":{"base_topic":base,"version":settings.protocol},
            "homeassistant":{"enabled":settings.discovery,"discovery_topic":settings.prefix,"status_topic":format!("{}/status",settings.prefix)},
            "advanced":{"retain_state":settings.retain,"transmit_power":n["transmit_power_dbm"]}}});
    // The network's current level; a network whose logging is off has no Zigbee2MQTT name.
    if let Some(level) = n["log_level"].as_str() {
        info["log_level"] = json!(level);
        info["config"]["advanced"]["log_level"] = json!(level);
    }
    if let Some(commit) = option_env!("ZEESM_SOURCE_COMMIT") {
        info["commit"] = json!(commit);
    }
    info
}
/// The `bridge/devices` inventory, encoded incrementally under the inventory packet limit.
async fn publish_devices(
    client: &AsyncClient,
    network: &Uuid,
    base: &str,
    cache: &Cache,
    linkquality: bool,
    endpoints: &Value,
) -> bool {
    let scenes = group_projection::member_scenes(cache);
    let Ok(devices) = payload::encode(
        &payload::Inventory {
            resources: &cache.resources,
            network: network.to_string(),
            linkquality,
            facts: &cache.facts["devices"],
            state: &cache.state,
            interviews: &cache.interviews,
            endpoints,
            scenes: &scenes,
        },
        wire::INVENTORY_BYTES - 1024,
    ) else {
        tracing::error!(%network,"MQTT inventory exceeds the bounded compatibility representation");
        return false;
    };
    client
        .publish_inventory(format!("{base}/bridge/devices"), devices)
        .await
        .is_ok()
}
/// The gateway's `bridge/health` report: when the gateway started, its memory (the private
/// resident part, which only this process holds, as the runtime summary's "memory in use") and
/// CPU share since the previous report (`cpu`, this session's own reading, so the runtime
/// summary's clients keep theirs), this network's devices and the free space where the gateway
/// keeps its data. Sizes are MiB; values the system cannot report are null.
pub(super) fn health(
    cache: &Cache,
    data_dir: &std::path::Path,
    cpu: &mut Option<(std::time::Instant, f64)>,
) -> Value {
    let (started, started_at) = crate::runtime_summary::started();
    let uptime = started.elapsed().as_secs_f64();
    let process = crate::runtime_summary::usage(uptime, cpu);
    let storage = crate::runtime_summary::storage(data_dir);
    let mib = |bytes: &Value| {
        bytes
            .as_u64()
            .map(|bytes| (bytes as f64 / 1_048_576.0 * 10.0).round() / 10.0)
    };
    let online = cache
        .resources
        .iter()
        .filter(|r| r["availability"] == "online")
        .count();
    json!({
        "process": {
            "started_at": started_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "uptime_sec": uptime as u64,
            "memory_used_mb": mib(&process["private_resident_bytes"]),
            "cpu_percent": process["cpu_percent_since_previous_request"],
        },
        "network": {"devices": cache.resources.len(), "devices_online": online},
        "storage": {"free_mb": mib(&storage["free_bytes"])},
    })
}
/// `bridge/info` (`info`) and `bridge/devices` (with its `endpoints`) alone, after a settings
/// change or an interview starting or ending.
pub(super) async fn publish_bridge(
    client: &AsyncClient,
    bases: &BTreeMap<Uuid, String>,
    settings: &Settings,
    cache: &Cache,
    info: bool,
    inventory: Option<&Value>,
) -> bool {
    for (network, base) in bases {
        if info
            && !publish(
                client,
                &format!("{base}/bridge/info"),
                bridge_info(cache, network, base, settings),
                true,
                QoS::AtLeastOnce,
            )
            .await
        {
            return false;
        }
        if let Some(endpoints) = inventory
            && !publish_devices(
                client,
                network,
                base,
                cache,
                cache.facts["backend_reports_lqi"] == true,
                endpoints,
            )
            .await
        {
            return false;
        }
    }
    true
}
/// Publish the bridge state, info and inventories (`full`, with the devices' `endpoints`) and
/// the state of the devices at `indices`. `lqi` holds the known last-hop LQI by resource ID.
pub(super) async fn publish_snapshot(
    client: &AsyncClient,
    bases: &BTreeMap<Uuid, String>,
    settings: &Settings,
    cache: &Cache,
    indices: &[usize],
    lqi: &Value,
    full: Option<&Value>,
) -> bool {
    let none = Value::Null;
    let (endpoints, full) = (full.unwrap_or(&none), full.is_some());
    for (network, base) in bases {
        let id = network.to_string();
        let context = context(cache, &id, base, settings);
        if full {
            if !publish(
                client,
                &format!("{base}/bridge/state"),
                json!({"state":"online"}),
                true,
                QoS::AtLeastOnce,
            )
            .await
            {
                return false;
            }
            if !publish(
                client,
                &format!("{base}/bridge/info"),
                bridge_info(cache, network, base, settings),
                true,
                QoS::AtLeastOnce,
            )
            .await
            {
                return false;
            }
            if !publish_devices(client, network, base, cache, context.linkquality, endpoints).await
            {
                return false;
            }
            if settings.discovery {
                for entity in crate::mqtt_entities::bridge(&context, &bridge_name(cache)) {
                    if !publish(
                        client,
                        &entity.topic,
                        entity.payload,
                        true,
                        QoS::AtLeastOnce,
                    )
                    .await
                    {
                        return false;
                    }
                }
            }
        }
        for resource in indices
            .iter()
            .filter_map(|index| cache.resources.get(*index))
            .filter(|r| r["network_id"] == id)
        {
            let Some(ieee) = resource["external_ids"]["ieee"].as_str() else {
                continue;
            };
            let resource_id = resource["id"].as_str().unwrap_or("");
            let facts = &cache.facts["devices"][resource_id];
            let fields = crate::mqtt_model::fields(resource, &cache.state);
            let mut data = serde_json::Map::new();
            crate::mqtt_color::state(resource, &cache.state, &mut data);
            for field in &fields {
                data.insert(
                    field.key.clone(),
                    crate::mqtt_model::value(field, &cache.state),
                );
            }
            crate::mqtt_model::inching_state(&fields, &mut data);
            // Firmware versions appear once a check or update of this session found them.
            if facts["ota"] == true
                && let Some(entry) = cache.ota.get(resource_id)
            {
                data.insert("update".into(), events::update_state(entry));
            }
            payload::link_quality(&mut data, resource, lqi);
            if settings.discovery && resource["ha_exposure"] == "mqtt" && full {
                for entity in crate::mqtt_entities::plan(resource, &cache.state, facts, &context) {
                    if !publish(
                        client,
                        &entity.topic,
                        entity.payload,
                        true,
                        QoS::AtLeastOnce,
                    )
                    .await
                    {
                        return false;
                    }
                }
            }
            // A light endpoint whose keys differ from a one-endpoint light also publishes its
            // own state for Home Assistant's JSON light.
            for light in crate::mqtt_entities::lights(resource, &fields)
                .into_iter()
                .filter(|l| l.own_topic)
            {
                if !publish(
                    client,
                    &format!("{base}/{ieee}/{}", light.endpoint),
                    light.state(&data),
                    settings.retain,
                    QoS::AtMostOnce,
                )
                .await
                {
                    return false;
                }
            }
            if !publish(
                client,
                &format!("{base}/{ieee}"),
                Value::Object(data),
                settings.retain,
                QoS::AtMostOnce,
            )
            .await
            {
                return false;
            }
            if full
                && !publish(
                    client,
                    &format!("{base}/{ieee}/availability"),
                    json!({"state":if resource["availability"]=="online"{"online"}else{"offline"}}),
                    true,
                    QoS::AtLeastOnce,
                )
                .await
            {
                return false;
            }
        }
    }
    true
}

/// Puts each device's imported identities (`crate::identity_map::connector_view`, by IEEE
/// address) into its facts as `identity`, where discovery planning reads them; the facts are
/// replaced at the next complete publication.
pub(super) fn attach_identities(cache: &mut Cache, mut identities: Value) {
    for resource in &cache.resources {
        let (Some(id), Some(ieee)) = (
            resource["id"].as_str(),
            resource["external_ids"]["ieee"].as_str(),
        ) else {
            continue;
        };
        if let Some(identity) = identities
            .as_object_mut()
            .and_then(|i| i.remove(&ieee.to_ascii_lowercase()))
            && let Some(facts) = cache.facts["devices"].get_mut(id)
        {
            facts["identity"] = identity;
        }
    }
}
pub(super) fn detach_identities(cache: &mut Cache) {
    if let Some(devices) = cache.facts["devices"].as_object_mut() {
        for facts in devices.values_mut() {
            if let Some(facts) = facts.as_object_mut() {
                facts.remove("identity");
            }
        }
    }
}
pub(super) async fn reconcile_discovery(
    app: &App,
    bases: &BTreeMap<Uuid, String>,
    settings: &Settings,
    cache: &mut Cache,
) -> anyhow::Result<()> {
    let mut owners = BTreeMap::new();
    if settings.discovery && !cache.removed {
        let id = cache.network.to_string();
        let base = &bases[&cache.network];
        let context = context(cache, &id, base, settings);
        for resource in &cache.resources {
            if resource["ha_exposure"] != "mqtt" {
                continue;
            }
            let Some(owner) = resource["id"]
                .as_str()
                .and_then(|id| id.parse::<Uuid>().ok())
            else {
                continue;
            };
            let facts = &cache.facts["devices"][owner.to_string()];
            for entity in crate::mqtt_entities::plan(resource, &cache.state, facts, &context) {
                owners.insert(entity.topic, owner);
            }
        }
        for entity in crate::mqtt_entities::bridge(&context, &bridge_name(cache)) {
            owners.insert(entity.topic, cache.network);
        }
        for (owner, topic) in group_projection::discovery_topics(cache, &context) {
            owners.insert(topic, owner);
        }
    }
    let topics = owners.keys().cloned().collect::<Vec<_>>();
    if cache.discovery_topics.as_ref() != Some(&topics) {
        let response = app
            .call(
                "mqtt",
                Action::DiscoveryLedger(crate::mqtt_discovery::Request::Plan {
                    network: cache.network,
                    topics: topics.clone(),
                    owners,
                }),
            )
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;
        let generation: Uuid = serde_json::from_value(response["generation"].clone())?;
        cache.discovery_removals = response["stale"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t.as_str().map(|t| (t.to_owned(), generation)))
            .collect();
        cache.discovery_topics = Some(topics);
    }
    cleanup::replan(cache);
    Ok(())
}

/// Device availability, while state is retained device, light endpoint and group state, and
/// with health reports the retained report.
pub(super) async fn reconcile_availability(
    app: &App,
    bases: &BTreeMap<Uuid, String>,
    settings: &Settings,
    cache: &mut Cache,
) -> anyhow::Result<()> {
    let base = &bases[&cache.network];
    let mut topics = vec![];
    for resource in &cache.resources {
        let Some(ieee) = resource["external_ids"]["ieee"].as_str() else {
            continue;
        };
        topics.push(format!("{base}/{ieee}/availability"));
        if settings.retain {
            topics.push(format!("{base}/{ieee}"));
            let fields = crate::mqtt_model::fields(resource, &cache.state);
            for light in crate::mqtt_entities::lights(resource, &fields)
                .into_iter()
                .filter(|l| l.own_topic)
            {
                topics.push(format!("{base}/{ieee}/{}", light.endpoint));
            }
        }
    }
    if settings.retain {
        topics.extend(group_projection::state_topics(cache, base));
    }
    // The retained health report, removed like retained state when reports stop.
    if settings.health.is_some() && !cache.removed {
        topics.push(format!("{base}/bridge/health"));
    }
    topics.sort_unstable();
    topics.dedup();
    if cache.availability_topics.as_ref() != Some(&topics) {
        let response = app
            .call(
                "mqtt",
                Action::DiscoveryLedger(crate::mqtt_discovery::Request::PlanAvailability {
                    network: cache.network,
                    topics: topics.clone(),
                }),
            )
            .await
            .map_err(|e| anyhow::anyhow!(e.message))?;
        let generation: Uuid = serde_json::from_value(response["generation"].clone())?;
        cache.availability_removals = response["stale"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t.as_str().map(|t| (t.to_owned(), generation)))
            .collect();
        cache.availability_topics = Some(topics);
    }
    cleanup::replan(cache);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every bridge sensor reads a value the reports carry: the `value_json` path of each
    /// guarded template resolves to a value in `bridge/health` or `bridge/info`, and the health
    /// report counts this network's devices.
    #[test]
    fn bridge_sensors_read_values_the_reports_carry() {
        let network = Uuid::new_v4();
        let mut cache = Cache::new(network);
        cache.resources = ["online", "offline", "online"]
            .iter()
            .map(|availability| json!({"availability":availability}))
            .collect();
        cache.facts = json!({"network":{"backend":"znp","firmware":"Z-Stack 3.x.0 20260310","channel":20,
            "coordinator_identity":{"coordinator_ieee":"0x00124b0000000001","pan_id":6754,
                "extended_pan_id":"0xdd00000000000001"}}});
        let data_dir = std::env::temp_dir();
        // A previous reading two seconds ago, so the CPU share has a window.
        let mut cpu = Some((std::time::Instant::now() - Duration::from_secs(2), 0.0));
        let report = health(&cache, &data_dir, &mut cpu);
        assert_eq!(report["network"], json!({"devices":3,"devices_online":2}));
        let started = report["process"]["started_at"].as_str().unwrap();
        assert!(
            chrono::DateTime::parse_from_rfc3339(started).is_ok(),
            "{report}"
        );
        let settings = Settings {
            availability: "zeesm/net/bridge/state".into(),
            discovery: true,
            prefix: "homeassistant".into(),
            retain: false,
            ota_updates: false,
            protocol: 4,
            health: Some(Health {
                every: Duration::from_secs(60),
                data_dir,
            }),
        };
        let info = bridge_info(&cache, &network, "zeesm/net", &settings);
        let id = network.to_string();
        let sensors = crate::mqtt_entities::bridge(
            &context(&cache, &id, "zeesm/net", &settings),
            "zeesm Test",
        )
        .into_iter()
        .filter(|e| {
            e.payload["value_template"]
                .as_str()
                .is_some_and(|t| t.contains(" is not none"))
        })
        .collect::<Vec<_>>();
        assert_eq!(sensors.len(), 11);
        for sensor in sensors {
            let payload = &sensor.payload;
            let source = match payload["state_topic"].as_str().unwrap() {
                "zeesm/net/bridge/health" => &report,
                "zeesm/net/bridge/info" => &info,
                other => panic!("{other} is no report topic"),
            };
            let template = payload["value_template"].as_str().unwrap();
            let path = template
                .split(" is not none")
                .next()
                .and_then(|condition| condition.rsplit(" and ").next())
                .and_then(|path| path.strip_prefix("value_json."))
                .unwrap();
            let value = path.split('.').fold(source, |value, key| &value[key]);
            assert!(!value.is_null(), "{path} has no value in {source}");
        }
    }
}
