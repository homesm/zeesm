//! Optional MQTT mapping over shared application services. No device-specific decoders live here.
use crate::{
    app::{Action, App},
    config::Config,
    model::{Cursor, OperationRequest},
};
use rumqttc::QoS;
#[path = "mqtt_cleanup.rs"]
mod cleanup;
#[path = "mqtt_bridge_events.rs"]
mod events;
#[path = "mqtt_group_projection.rs"]
mod group_projection;
#[path = "mqtt_payload.rs"]
mod payload;
#[path = "mqtt_publication.rs"]
mod publication;
#[path = "mqtt_client.rs"]
mod wire;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, time::Duration};
use uuid::Uuid;
use wire::{Client as AsyncClient, Event};

/// Broker sessions for the on-demand connector status: one per network, and how many of
/// them the broker has currently accepted. Each session task owns its counts.
pub(crate) static SESSIONS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
pub(crate) static CONNECTED: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
struct Live(bool);
impl Live {
    fn new() -> Self {
        SESSIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self(false)
    }
    fn set(&mut self, connected: bool) {
        if connected != self.0 {
            if connected {
                CONNECTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            } else {
                CONNECTED.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            }
            self.0 = connected;
        }
    }
}
impl Drop for Live {
    fn drop(&mut self) {
        self.set(false);
        SESSIONS.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

/// One session's publication settings.
struct Settings {
    /// `<base>/bridge/state`.
    availability: String,
    discovery: bool,
    /// Home Assistant discovery prefix; its `<prefix>/status` carries the birth message.
    prefix: String,
    /// Device and group state is published retained.
    retain: bool,
    /// Home Assistant update entities offer installation.
    ota_updates: bool,
    /// The MQTT protocol level: 4 for MQTT 3.1.1, 5 for MQTT 5.
    protocol: u8,
    /// `[mqtt].health_interval_minutes`: retained `bridge/health` reports and the bridge
    /// device's gateway and coordinator sensors; none while it is 0.
    health: Option<Health>,
}
/// How often `bridge/health` is published, and the directory whose free space it reports.
struct Health {
    every: Duration,
    data_dir: std::path::PathBuf,
}
/// A management request awaiting its operation. Requests made of several operations run them
/// one after another; step `n > 0` is admitted under the durable key `<key>:<n>`.
struct Pending {
    topic: String,
    transaction: Value,
    request: crate::mqtt_management::Request,
    network: Uuid,
    key: Option<String>,
    payload_hash: String,
    step: u16,
    /// What the step in flight touches (a cluster, a binding or group record), as the
    /// application task resolved it.
    detail: Value,
    /// Compact outcomes of the finished steps.
    outcomes: Vec<Value>,
    /// The final reply, kept when the broker connection was lost as it was published; the
    /// next connection publishes it once.
    reply: Option<Value>,
    _permit: tokio::sync::OwnedSemaphorePermit,
}
/// A group command's further operations, admitted one after another (a group takes one
/// operation at a time).
struct Chain {
    /// The group as the message addressed it.
    name: String,
    rest: std::collections::VecDeque<OperationRequest>,
}
/// Group commands whose further operations wait at once.
const CHAINS: usize = 64;
/// How long binding, group and scene changes wait before `bridge/devices` is published again,
/// so that device setup binding many devices republishes the inventory once per interval.
const INVENTORY_DELAY: Duration = Duration::from_secs(5);
struct Cache {
    groups: group_projection::Groups,
    cleanup: cleanup::Scheduler,
    retry_after: Option<tokio::time::Instant>,
    availability_topics: Option<Vec<String>>,
    availability_removals: BTreeMap<String, Uuid>,
    discovery_topics: Option<Vec<String>>,
    discovery_removals: BTreeMap<String, Uuid>,
    network: Uuid,
    resources: Vec<Value>,
    state: Value,
    components: BTreeMap<String, usize>,
    cursor: Option<Cursor>,
    /// The network was removed: only retire its retained topics, then disconnect.
    removed: bool,
    /// The network was saved to disk: keep its retained topics as they are and disconnect;
    /// the connector starts a new session when the network is loaded again.
    saved: bool,
    /// The network's backup-radio state last seen; None until the first network change.
    on_backup: Option<Value>,
    /// What the gateway knows beyond the components, read for each complete publication:
    /// `devices` (firmware, node type, identify and OTA support, network address by
    /// resource ID), `network`, `lqi` and `backend_reports_lqi`.
    facts: Value,
    /// Firmware versions the connector saw in OTA operations, by resource ID.
    ota: BTreeMap<String, Value>,
    /// Interview operations announced as started on `bridge/event`, with the resource each
    /// interviews (`IN_PROGRESS` in `bridge/devices`).
    interviews: BTreeMap<Uuid, String>,
    /// Home Assistant came online: republish discovery and state at this time.
    birth_at: Option<tokio::time::Instant>,
    /// Bindings, groups or scenes changed: publish `bridge/devices` at this time, once for
    /// every change until then.
    inventory_at: Option<tokio::time::Instant>,
    /// The time for that publication came.
    inventory_due: bool,
    /// Republish everything at the next update without a new snapshot.
    republish: bool,
    /// Group commands waiting for an operation, by that operation.
    chains: BTreeMap<Uuid, Chain>,
}
impl Cache {
    fn new(network: Uuid) -> Self {
        Self {
            groups: group_projection::Groups::default(),
            cleanup: cleanup::Scheduler::default(),
            retry_after: None,
            network,
            availability_topics: None,
            availability_removals: BTreeMap::new(),
            discovery_topics: None,
            discovery_removals: BTreeMap::new(),
            resources: vec![],
            state: json!({}),
            components: BTreeMap::new(),
            cursor: None,
            removed: false,
            saved: false,
            on_backup: None,
            facts: json!({}),
            ota: BTreeMap::new(),
            interviews: Default::default(),
            birth_at: None,
            inventory_at: None,
            inventory_due: false,
            republish: false,
            chains: BTreeMap::new(),
        }
    }
    fn index(&mut self) {
        self.components.clear();
        for (index, r) in self.resources.iter().enumerate() {
            if let Some(components) = r["components"].as_array() {
                for c in components {
                    if let Some(id) = c["id"].as_str() {
                        self.components.insert(id.into(), index);
                    }
                }
            }
        }
    }
    fn snapshot(&mut self, frozen: crate::app::stream_snapshot::Frozen) -> anyhow::Result<Value> {
        self.groups = group_projection::Groups::default();
        let mut resources = vec![];
        let mut state = serde_json::Map::new();
        for page in &frozen.shared.pages {
            let mut data: Value = serde_json::from_slice(&page.bytes)?;
            for (collection, kind) in [("groups", "group.upsert"), ("scenes", "scene.upsert")] {
                if let Value::Array(values) = data[collection].take() {
                    for value in values {
                        if value["network_id"] == self.network.to_string() {
                            self.groups.change(kind, "", value);
                        }
                    }
                }
            }
            if let Value::Array(values) = data["resources"].take() {
                resources.extend(
                    values
                        .into_iter()
                        .filter(|r| r["network_id"] == self.network.to_string())
                        .map(payload::resource),
                );
            }
            if let Value::Object(values) = data["state"].take() {
                state.extend(
                    values
                        .into_iter()
                        .map(|(key, value)| (key, payload::observation(&value))),
                );
            }
        }
        self.resources = resources;
        self.state = Value::Object(state);
        self.index();
        Ok(json!({"mode":"snapshot","at":frozen.at}))
    }
}
/// The `endpoints` of the facts just read, out of the cache.
fn take_endpoints(cache: &mut Cache) -> Value {
    cache
        .facts
        .as_object_mut()
        .and_then(|facts| facts.remove("endpoints"))
        .unwrap_or(Value::Null)
}
fn later(cache: &mut Cache) {
    cache.retry_after = Some(tokio::time::Instant::now() + Duration::from_secs(1));
}
async fn update_model(
    app: &App,
    client: &AsyncClient,
    bases: &BTreeMap<Uuid, String>,
    settings: &Settings,
    cache: &mut Cache,
    pending: &mut BTreeMap<Uuid, Pending>,
) {
    if cache
        .retry_after
        .is_some_and(|at| tokio::time::Instant::now() < at)
    {
        return;
    }
    cache.retry_after = None;
    if cache.removed {
        retire_model(app, bases, settings, cache).await;
        return;
    }
    let base = bases[&cache.network].clone();
    loop {
        // A fresh snapshot cannot recover transient actions. Announce this
        // boundary explicitly instead of retaining or synthesizing old presses.
        if cache.cursor.is_none() && !publish(client,
            &format!("{base}/bridge/event"),
            json!({"type":"device_event_gap","data":{"reason":"connector_synchronizing","network_id":cache.network}}),
            false, QoS::AtLeastOnce).await {
            later(cache);
            return;
        }
        let filter = crate::stream_filter::Filter {
            networks: [cache.network].into(),
            ..Default::default()
        };
        let result = if cache.cursor.is_none() {
            match app.freeze_stream_snapshot("mqtt", filter).await {
                Ok(frozen) => cache
                    .snapshot(frozen)
                    .map_err(|_| crate::model::ApiError::unavailable()),
                Err(error) => Err(error),
            }
        } else {
            // The batch carries the last-hop LQI of the devices whose state it changes.
            app.call(
                "mqtt",
                Action::MqttChanges {
                    after: cache.cursor.clone(),
                    filter,
                },
            )
            .await
        };
        let data = match result {
            Ok(data) => data,
            Err(error) if error.code == "history_gap" => {
                cache.cursor = None;
                continue;
            }
            Err(_) => {
                // A saved network no longer accepts stream filters either; it keeps its topics.
                if network_saved(app, cache.network).await {
                    cache.saved = true;
                    return;
                }
                // A removed network no longer accepts stream filters; retire its topics.
                if network_removed(app, cache.network).await {
                    cache.removed = true;
                    retire_model(app, bases, settings, cache).await;
                    return;
                }
                later(cache);
                return;
            }
        };
        let snapshot = data["mode"] == "snapshot";
        if snapshot {
            // Interviews that ended meanwhile are no longer in progress; their outcome is not
            // announced late, like other events.
            let mut ended = vec![];
            for id in cache.interviews.keys() {
                let op = app
                    .call(
                        "mqtt",
                        Action::Query {
                            collection: "operations".into(),
                            id: Some(id.to_string()),
                            limit: 1,
                            cursor: None,
                        },
                    )
                    .await;
                if !op.is_ok_and(|op| {
                    ["queued", "running"].contains(&op["status"].as_str().unwrap_or(""))
                }) {
                    ended.push(*id);
                }
            }
            for id in ended {
                cache.interviews.remove(&id);
            }
        }
        let mut full = snapshot || std::mem::take(&mut cache.republish);
        let mut groups_changed = snapshot;
        // `bridge/info` after a settings change, `bridge/devices` when an interview starts or ends.
        let (mut info, mut inventory) = (false, std::mem::take(&mut cache.inventory_due));
        // Endpoint changes wait so that a burst of them is published once.
        let mut endpoints_changed = false;
        let mut dirty = std::collections::BTreeSet::new();
        let mut outcomes = vec![];
        let mut announcements = vec![];
        if !snapshot && let Some(changes) = data["changes"].as_array() {
            for change in changes {
                match change["kind"].as_str() {
                    Some("resource.upsert")
                        if change["data"]["network_id"] == cache.network.to_string() =>
                    {
                        let previous = cache
                            .resources
                            .iter()
                            .find(|r| r["id"] == change["data"]["id"]);
                        // Records restored or loaded while the network is not running did
                        // not join it, though they may say when they joined before.
                        if previous.is_some() || cache.facts["network"]["state"] == "ready" {
                            announcements.extend(events::resource(previous, &change["data"]));
                        }
                        if let Some(old) = cache
                            .resources
                            .iter_mut()
                            .find(|r| r["id"] == change["data"]["id"])
                        {
                            if let Some(components) = old["components"].as_array() {
                                for component in components {
                                    if let Some(id) = component["id"].as_str()
                                        && !change["data"]["components"]
                                            .as_array()
                                            .is_some_and(|next| next.iter().any(|c| c["id"] == id))
                                        && let Some(state) = cache.state.as_object_mut()
                                    {
                                        state.retain(|path, _| {
                                            path.split_once('/').is_none_or(|(c, _)| c != id)
                                        });
                                    }
                                }
                            }
                            *old = payload::resource(change["data"].clone());
                        } else {
                            cache
                                .resources
                                .push(payload::resource(change["data"].clone()));
                        }
                        cache.index();
                        full = true;
                    }
                    // A device that left is announced when its join interview brings it back.
                    Some("resource.rejoined")
                        if change["data"]["network_id"] == cache.network.to_string()
                            && change["data"]["left"] == false =>
                    {
                        if let Some(resource) = cache
                            .resources
                            .iter()
                            .find(|r| r["id"] == change["data"]["resource_id"])
                            && let Some(announcement) =
                                events::rejoined(resource, &change["data"]["kind"])
                        {
                            announcements.push(announcement);
                        }
                    }
                    Some("resource.removed")
                        if change["data"]["network_id"] == cache.network.to_string() =>
                    {
                        if let Some(old) = cache
                            .resources
                            .iter()
                            .find(|r| r["id"] == change["data"]["id"])
                        {
                            let ids = old["components"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter_map(|c| c["id"].as_str())
                                .collect::<std::collections::BTreeSet<_>>();
                            if let Some(state) = cache.state.as_object_mut() {
                                state.retain(|p, _| {
                                    p.split_once('/').is_none_or(|(c, _)| !ids.contains(c))
                                });
                            }
                            announcements.push(events::removed(old));
                        }
                        if let Some(id) = change["data"]["id"].as_str() {
                            cache.ota.remove(id);
                        }
                        cache.resources.retain(|r| r["id"] != change["data"]["id"]);
                        cache.index();
                        dirty.clear();
                        full = true;
                    }
                    Some("state") => {
                        if let Some(updates) = change["data"]["changes"].as_array() {
                            for update in updates {
                                if let Some(path) = update["path"].as_str()
                                    && let Some((component, property)) = path.split_once('/')
                                    && let Some(index) = cache.components.get(component)
                                {
                                    // A first battery voltage adds a field and its discovery.
                                    full |= property == crate::measurement::VOLTAGE_PROPERTY
                                        && cache.state.get(path).is_none();
                                    cache.state[path] =
                                        payload::observation(&update["observation"]);
                                    dirty.insert(*index);
                                    group_projection::mark(cache, component);
                                }
                            }
                        }
                    }
                    Some("event") => {
                        let component = change["target"]["id"].as_str().unwrap_or("");
                        if let Some(index) = cache.components.get(component) {
                            let resource = &cache.resources[*index];
                            let data = &change["data"];
                            // Lock activity, Zigbee2MQTT-style: non-retained, never state.
                            if data["capability"] == "zeesm.lock" && data["event"] == "lock_action"
                            {
                                let p = &data["parameters"];
                                let topic = format!(
                                    "{base}/{}",
                                    resource["external_ids"]["ieee"].as_str().unwrap_or("")
                                );
                                let value = json!({"lock_action":p["action"],"lock_action_source_name":p["source"],
                                    "lock_action_user":p["user"],"event_id":change["cursor"]});
                                if !publish(client, &topic, value, false, QoS::AtLeastOnce).await {
                                    cache.cursor = None;
                                    later(cache);
                                    return;
                                }
                            }
                            if data["capability"] == "zeesm.button" {
                                let (topic, value) = if data["event"] == "action" {
                                    let mut value = data["parameters"].clone();
                                    // Buttons on multi-button devices name the action
                                    // Zigbee2MQTT-style, e.g. `single_left`.
                                    if let Some(button) = resource["components"]
                                        .as_array()
                                        .and_then(|c| c.iter().find(|c| c["id"] == component))
                                        .and_then(|c| c["key"].as_str())
                                        .and_then(|key| key.strip_prefix("button_"))
                                        && let Some(action) = value["action"].as_str()
                                    {
                                        value["action"] =
                                            json!(if crate::vendor_lumi::button_first(
                                                resource["model"].as_str().unwrap_or(""),
                                            ) {
                                                format!("button_{button}_{action}")
                                            } else {
                                                format!("{action}_{button}")
                                            });
                                    }
                                    // Zigbee2MQTT names of cube gesture details.
                                    for (key, alias) in [
                                        ("side", "action_side"),
                                        ("from_side", "action_from_side"),
                                        ("angle", "action_angle"),
                                    ] {
                                        if let Some(v) = value.get(key).cloned() {
                                            value[alias] = v;
                                        }
                                    }
                                    value["event_id"] = change["cursor"].clone();
                                    value["action_endpoint"] = data["endpoint"].clone();
                                    (
                                        format!(
                                            "{base}/{}",
                                            resource["external_ids"]["ieee"].as_str().unwrap_or("")
                                        ),
                                        value,
                                    )
                                } else {
                                    (
                                        format!("{base}/bridge/event"),
                                        json!({"type":"device_event_gap","data":data,"event_id":change["cursor"]}),
                                    )
                                };
                                // Every delivered event gets its own non-retained,
                                // byte-charged publication; never enter state/dirty.
                                if !publish(client, &topic, value, false, QoS::AtLeastOnce).await {
                                    cache.cursor = None;
                                    later(cache);
                                    return;
                                }
                            }
                        }
                    }
                    Some("network.removed")
                        if change["target"]["id"] == cache.network.to_string() =>
                    {
                        cache.removed = true;
                        retire_model(app, bases, settings, cache).await;
                        return;
                    }
                    Some("network")
                        if change["target"]["id"] == cache.network.to_string()
                            && change["data"]["saved"] == true =>
                    {
                        cache.saved = true;
                        return;
                    }
                    Some("network") if change["target"]["id"] == cache.network.to_string() => {
                        // Switching radios, or the main radio answering again, is announced once.
                        let on_backup = &change["data"]["on_backup"];
                        if cache.on_backup.as_ref().is_some_and(|v| v != on_backup) {
                            let value = json!({"type":"coordinator_switch","data":{"network_id":cache.network,"on_backup":on_backup},"event_id":change["cursor"]});
                            let topic = format!("{base}/bridge/event");
                            if !publish(client, &topic, value, false, QoS::AtLeastOnce).await {
                                cache.cursor = None;
                                later(cache);
                                return;
                            }
                        }
                        cache.on_backup = Some(on_backup.clone());
                        cache.facts["network"]["state"] = change["data"]["state"].clone();
                        // A ready coordinator does not prove that every device is reachable.
                        if change["data"]["state"] != "ready" {
                            for resource in &mut cache.resources {
                                resource["availability"] = json!("unavailable");
                            }
                        }
                        full = true;
                    }
                    Some("operation") => {
                        let op = &change["data"];
                        dirty.extend(events::firmware(cache, op));
                        let interviews = cache.interviews.len();
                        announcements.extend(events::interview_operation(cache, op));
                        inventory |= cache.interviews.len() != interviews;
                        info |= op["action"] == "network.settings.set"
                            && op["status"] == "succeeded"
                            && op["target"]["id"] == cache.network.to_string();
                        // Imported identities change discovery records: publish them again.
                        full |= op["action"] == crate::identity_map::ACTION
                            && op["status"] == "succeeded"
                            && op["result"]["applied"] == true
                            && op["target"]["id"] == cache.network.to_string();
                        // Device endpoints list the reporting a verified readback recorded.
                        endpoints_changed |= op["status"] == "succeeded"
                            && matches!(
                                op["action"].as_str(),
                                Some("reporting.configure" | "reporting.read")
                            );
                        outcomes.push(op.clone());
                    }
                    Some(
                        kind
                        @ ("group.upsert" | "group.removed" | "scene.upsert" | "scene.removed"),
                    ) => {
                        let changed = cache.groups.change(
                            kind,
                            change["target"]["id"].as_str().unwrap_or(""),
                            change["data"].clone(),
                        );
                        groups_changed |= changed;
                        // Group and scene entities follow the inventory.
                        full |= changed && settings.discovery;
                        // So do the scenes of the devices' endpoints.
                        endpoints_changed |= changed;
                    }
                    // Device endpoints list their confirmed bindings; the stream filter passes
                    // only this network's.
                    Some("binding.upsert" | "binding.removed") => {
                        endpoints_changed = true;
                    }
                    _ => {}
                }
            }
        }
        if endpoints_changed && !full && cache.inventory_at.is_none() {
            cache.inventory_at = Some(tokio::time::Instant::now() + INVENTORY_DELAY);
        }
        for announcement in announcements {
            if !publish(
                client,
                &format!("{base}/bridge/event"),
                announcement,
                false,
                QoS::AtLeastOnce,
            )
            .await
            {
                cache.cursor = None;
                later(cache);
                return;
            }
        }
        if full {
            // One read for the whole republication: what the gateway knows of each device,
            // its last-hop LQI and whether the backend reports LQI.
            let Ok(facts) = app
                .call("mqtt", Action::MqttDeviceFacts(cache.network))
                .await
            else {
                cache.cursor = None;
                later(cache);
                return;
            };
            cache.facts = facts;
            // The identities earlier installations gave the devices, for this publication's
            // discovery records; read only while discovery is on.
            if settings.discovery {
                let Ok(identities) = app
                    .call("mqtt", Action::MqttIdentities(cache.network))
                    .await
                else {
                    cache.cursor = None;
                    later(cache);
                    return;
                };
                publication::attach_identities(cache, identities);
            }
            // Endpoints serve this publication of `bridge/devices` only; the cache keeps none.
            let endpoints = take_endpoints(cache);
            if publication::reconcile_availability(app, bases, settings, cache)
                .await
                .is_err()
            {
                tracing::error!(network = %cache.network, "MQTT availability reconciliation failed; publication paused");
                cache.cursor = None;
                later(cache);
                return;
            }
            if publication::reconcile_discovery(app, bases, settings, cache)
                .await
                .is_err()
            {
                tracing::error!(network = %cache.network, "MQTT discovery reconciliation failed; publication paused");
                cache.cursor = None;
                later(cache);
                return;
            }
            let all = (0..cache.resources.len()).collect::<Vec<_>>();
            cache.inventory_at = None;
            let lqi = cache.facts["lqi"].clone();
            let published = publication::publish_snapshot(
                client,
                bases,
                settings,
                cache,
                &all,
                &lqi,
                Some(&endpoints),
            )
            .await;
            // Identities serve this publication's discovery only; the cache keeps none.
            publication::detach_identities(cache);
            if !published {
                cache.cursor = None;
                later(cache);
                return;
            }
        } else if info || inventory {
            let Ok(facts) = app
                .call("mqtt", Action::MqttDeviceFacts(cache.network))
                .await
            else {
                cache.cursor = None;
                later(cache);
                return;
            };
            cache.facts = facts;
            let endpoints = take_endpoints(cache);
            if inventory {
                cache.inventory_at = None;
            }
            if !publication::publish_bridge(
                client,
                bases,
                settings,
                cache,
                info,
                inventory.then_some(&endpoints),
            )
            .await
            {
                cache.cursor = None;
                later(cache);
                return;
            }
        }
        if !full && !dirty.is_empty() {
            let indices = dirty.into_iter().collect::<Vec<_>>();
            if !publication::publish_snapshot(
                client,
                bases,
                settings,
                cache,
                &indices,
                &data["lqi"],
                None,
            )
            .await
            {
                cache.cursor = None;
                later(cache);
                return;
            }
        }
        if !group_projection::publish(client, &base, settings, cache, full || groups_changed).await
        {
            cache.cursor = None;
            later(cache);
            return;
        }
        if snapshot {
            // Operations finished meanwhile are not seen again; their chains end here.
            for (_, chain) in std::mem::take(&mut cache.chains) {
                command_refused(
                    client,
                    cache.network,
                    &base,
                    &chain.name,
                    "the connector resynchronized; later properties of the message were not sent",
                )
                .await;
            }
            // Replies the lost connection did not carry go out now, once.
            let unsent = pending
                .iter()
                .filter(|(_, entry)| entry.reply.is_some())
                .map(|(id, _)| *id)
                .collect::<Vec<_>>();
            for id in unsent {
                let Some(entry) = pending.get(&id) else {
                    continue;
                };
                let reply = entry.reply.clone().unwrap_or(Value::Null);
                if !publish(client, &entry.topic, reply, false, QoS::AtLeastOnce).await {
                    cache.cursor = None;
                    later(cache);
                    return;
                }
                pending.remove(&id);
            }
            for id in pending.keys() {
                if let Ok(op) = app
                    .call(
                        "mqtt",
                        Action::Query {
                            collection: "operations".into(),
                            id: Some(id.to_string()),
                            limit: 1,
                            cursor: None,
                        },
                    )
                    .await
                {
                    outcomes.push(op);
                }
            }
        }
        let mut kept = false;
        for op in outcomes {
            if ["queued", "running"].contains(&op["status"].as_str().unwrap_or("")) {
                continue;
            }
            let Some(id) = op["operation_id"]
                .as_str()
                .and_then(|id| id.parse::<Uuid>().ok())
            else {
                continue;
            };
            if let Some(chain) = cache.chains.remove(&id) {
                if op["status"] == "succeeded" {
                    next_in_chain(app, client, &base, cache, chain).await;
                } else {
                    command_refused(
                        client,
                        cache.network,
                        &base,
                        &chain.name,
                        "an earlier operation of the message did not succeed; its later properties were not sent",
                    )
                    .await;
                }
            }
            if let Some(entry) = pending.remove(&id) {
                kept |= drive(app, client, entry, Some(op), pending).await;
            }
        }
        // A reply that could not be published goes out with the next snapshot pass: on the
        // next connection, or after a second when the connection stayed up.
        if kept {
            cache.cursor = None;
            later(cache);
            return;
        }
        cache.cursor = serde_json::from_value(data["at"].clone()).ok();
        if data["more"] != true {
            return;
        }
    }
}
pub struct Prepared {
    config: Config,
    wire: wire::Prepared,
    /// Also retire topics still owned by networks removed from the configuration.
    orphans: bool,
}
impl Prepared {
    pub fn new(config: Config) -> anyhow::Result<Self> {
        let wire = wire::Prepared::new(&config.mqtt)?;
        Ok(Self {
            config,
            wire,
            orphans: true,
        })
    }
    pub fn only_new_networks(mut self, current: &Config) -> Option<Self> {
        self.config
            .networks
            .retain(|n| !current.networks.iter().any(|old| old.id == n.id));
        self.orphans = false;
        (!self.config.networks.is_empty()).then_some(self)
    }
    pub fn start(self, app: App) -> tokio::task::JoinHandle<()> {
        let config = self.config;
        let mut tasks = Vec::new();
        let outbound = app.outbound_bytes.clone();
        for network in config
            .networks
            .iter()
            .filter(|n| !config.mqtt.excluded_networks.contains(&n.id))
        {
            tasks.push(start_network(
                app.clone(),
                &config,
                network.id,
                false,
                &self.wire,
                outbound.clone(),
            ));
        }
        let mut tasks = Tasks(tasks);
        let (orphans, wire) = (self.orphans, self.wire);
        tokio::spawn(async move {
            if orphans {
                // A removal interrupted by a restart left owned topics; finish retiring them.
                let owned = app
                    .call(
                        "mqtt",
                        Action::DiscoveryLedger(crate::mqtt_discovery::Request::Networks),
                    )
                    .await
                    .ok()
                    .and_then(|v| serde_json::from_value::<Vec<Uuid>>(v).ok())
                    .unwrap_or_default();
                for network in owned
                    .into_iter()
                    .filter(|id| !config.networks.iter().any(|n| n.id == *id))
                {
                    // A saved network still owns its topics; only removed networks retire.
                    if !network_removed(&app, network).await {
                        continue;
                    }
                    tasks.0.push(start_network(
                        app.clone(),
                        &config,
                        network,
                        true,
                        &wire,
                        outbound.clone(),
                    ));
                }
            }
            let _tasks = tasks;
            std::future::pending::<()>().await;
        })
    }
}
/// The network is saved to disk: found, but not loaded.
async fn network_saved(app: &App, network: Uuid) -> bool {
    app.call(
        "mqtt",
        Action::Query {
            collection: "networks".into(),
            id: Some(network.to_string()),
            limit: 1,
            cursor: None,
        },
    )
    .await
    .is_ok_and(|n| n["saved"] == true)
}
async fn network_removed(app: &App, network: Uuid) -> bool {
    app.call(
        "mqtt",
        Action::Query {
            collection: "networks".into(),
            id: Some(network.to_string()),
            limit: 1,
            cursor: None,
        },
    )
    .await
    .is_err_and(|e| e.code == "not_found")
}
/// Plan empty ownership so the cleanup scheduler tombstones every owned topic.
async fn retire_model(
    app: &App,
    bases: &BTreeMap<Uuid, String>,
    settings: &Settings,
    cache: &mut Cache,
) {
    cache.resources.clear();
    cache.state = json!({});
    cache.groups = group_projection::Groups::default();
    cache.index();
    cache.cursor = None;
    if publication::reconcile_availability(app, bases, settings, cache)
        .await
        .is_err()
        || publication::reconcile_discovery(app, bases, settings, cache)
            .await
            .is_err()
    {
        later(cache);
    }
}
fn retired(cache: &Cache) -> bool {
    cache.removed
        && cache.retry_after.is_none()
        && cache.availability_topics.is_some()
        && cache.discovery_topics.is_some()
        && cache.availability_removals.is_empty()
        && cache.discovery_removals.is_empty()
        && cleanup::idle(cache)
}
struct Tasks(Vec<tokio::task::JoinHandle<()>>);
impl Drop for Tasks {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}
/// A device command topic below the base: `<device>/<verb>`, `<device>/<verb>/<property>`,
/// `<device>/<endpoint>/<verb>` or `<device>/<endpoint>/<verb>/<property>`, the verb `set`
/// or `get` and the endpoint a number from 1 to 240.
struct DeviceTopic<'a> {
    name: &'a str,
    endpoint: Option<u8>,
    verb: &'a str,
    property: Option<&'a str>,
}
fn device_topic(tail: &str) -> Option<DeviceTopic<'_>> {
    let parts = tail.split('/').collect::<Vec<_>>();
    let verb = |v: &str| matches!(v, "set" | "get");
    let endpoint = |e: &str| {
        e.parse::<u8>()
            .ok()
            .filter(|n| (1..=240).contains(n) && !e.starts_with('0'))
    };
    let (name, endpoint, verb_part, property) = match parts.as_slice() {
        [name, v] if verb(v) => (*name, None, *v, None),
        [name, v, property] if verb(v) => (*name, None, *v, Some(*property)),
        [name, e, v] if verb(v) => (*name, Some(endpoint(e)?), *v, None),
        [name, e, v, property] if verb(v) => (*name, Some(endpoint(e)?), *v, Some(*property)),
        _ => return None,
    };
    (!name.is_empty() && name != "bridge" && property.is_none_or(|p| !p.is_empty())).then_some(
        DeviceTopic {
            name,
            endpoint,
            verb: verb_part,
            property,
        },
    )
}
fn start_network(
    app: App,
    config: &Config,
    network: Uuid,
    removed: bool,
    prepared: &wire::Prepared,
    outbound: std::sync::Arc<tokio::sync::Semaphore>,
) -> tokio::task::JoinHandle<()> {
    let base = config
        .mqtt
        .base_topics
        .get(&network)
        .cloned()
        .unwrap_or_else(|| format!("zeesm/{network}"));
    let settings = Settings {
        availability: format!("{base}/bridge/state"),
        discovery: config.mqtt.discovery,
        prefix: config.mqtt.discovery_prefix.clone(),
        retain: config.mqtt.retain_state,
        ota_updates: config.mqtt.ota_updates,
        protocol: if config.mqtt.protocol == "5" { 5 } else { 4 },
        health: (config.mqtt.health_interval_minutes > 0).then(|| Health {
            every: Duration::from_secs(u64::from(config.mqtt.health_interval_minutes) * 60),
            data_dir: config.data_dir.clone(),
        }),
    };
    let (client, mut events) = wire::connect(
        prepared,
        &format!("{}-{network}", config.mqtt.client_id),
        &settings.availability,
        outbound,
    );
    let mut connection = client.connection();
    let (tx, mut rx) = tokio::sync::mpsc::channel(128);
    let inbound_bytes = std::sync::Arc::new(tokio::sync::Semaphore::new(1024 * 1024));
    let command_prefix = format!("{base}/");
    // Home Assistant's birth and last-will messages.
    let status_topic = format!("{}/status", settings.prefix);
    let worker_status = status_topic.clone();
    let worker = tokio::spawn(async move {
        let mut backoff = 1;
        let mut rejected = 0_u64;
        let mut last_warning = None;
        loop {
            match events.poll().await {
                Ok(Event::Connected) => {
                    backoff = 1;
                }
                Ok(Event::Publish(p)) => {
                    // Retained availability/discovery values are not inputs. Only live
                    // tombstone echoes, this network's command filters and Home Assistant's
                    // live birth message need queuing.
                    let command = p.topic.strip_prefix(&command_prefix).is_some_and(|tail| {
                        tail.starts_with("bridge/request/") || device_topic(tail).is_some()
                    }) || p.topic == worker_status;
                    if p.retain || (!command && !p.payload.is_empty()) {
                        continue;
                    }
                    let bytes = p.topic.len() + p.payload.len() + 128;
                    let Ok(permit) = inbound_bytes
                        .clone()
                        .try_acquire_many_owned(bytes.min(u32::MAX as usize) as u32)
                    else {
                        overload(&mut rejected, &mut last_warning, network);
                        continue;
                    };
                    if tx.try_send((events.generation(), p, permit)).is_err() {
                        overload(&mut rejected, &mut last_warning, network);
                    }
                }
                Ok(_) => {}
                Err(_) => {
                    if tx.is_closed() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(
                        backoff * 1000 + rand::random::<u16>() as u64 % 250,
                    ))
                    .await;
                    backoff = (backoff * 2).min(60);
                }
            }
        }
    });
    let worker = Tasks(vec![worker]);
    tokio::spawn(async move {
        let _worker = worker;
        let bases = BTreeMap::from([(network, base)]);
        let mut updates = app.updates();
        let _following = app.follow();
        let mut connected = false;
        let mut live = Live::new();
        let mut pending: BTreeMap<Uuid, Pending> = BTreeMap::new();
        let mut cache = Cache::new(network);
        cache.removed = removed;
        let mut log_lines = crate::logging::ring::subscribe();
        let mut log_follow = None;
        // The next `bridge/health` report, and the CPU time at the previous one: the first
        // report's CPU share covers the time since the gateway started.
        let mut health_at = None;
        let mut cpu = Some((crate::runtime_summary::started().0, 0.0));
        loop {
            if connected && retired(&cache) {
                retire_bridge(&client, &bases[&network], &mut connection).await;
                break;
            }
            // The session ends without touching retained device or discovery topics.
            if cache.saved {
                if connected {
                    close_saved(&client, &bases[&network], &mut connection).await;
                }
                break;
            }
            let cleanup_at = cleanup::deadline(&cache);
            tokio::select! {
                status=connection.changed()=>{
                    if status.is_err(){break;}
                    let state=*connection.borrow_and_update();
                    connected=state.ready;
                    live.set(connected);
                    if connected {
                        if !cache.removed {
                            for base in bases.values() {
                                for suffix in ["+/set","+/get","+/set/+","+/get/+","+/+/set","+/+/get","+/+/set/+","+/+/get/+","bridge/request/#"] {
                                    let _=client.subscribe(format!("{base}/{suffix}"),QoS::AtLeastOnce).await;
                                }
                            }
                            if settings.discovery {
                                let _=client.subscribe(&status_topic,QoS::AtLeastOnce).await;
                            }
                        }
                        cache.cleanup=cleanup::Scheduler::default();
                        cache.availability_topics=None;
                        cache.discovery_topics=None;
                        cache.cursor=None;
                        cache.retry_after=None;
                        log_follow=if cache.removed {None} else {LogFollow::start(&app).await};
                        update_model(&app,&client,&bases,&settings,&mut cache,&mut pending).await;
                        // The first report waits until the network's devices are read.
                        health_at=settings.health.as_ref().filter(|_|!cache.removed).map(|_|tokio::time::Instant::now());
                    } else {
                        cache.cursor=None;
                        log_follow=None;
                    }
                },
                event=rx.recv()=>match event{
                    Some((generation,p,_permit))=>{
                        if !connected || !client.current(generation){continue;}
                        if p.payload.is_empty() && !p.retain && cleanup::echo(&mut cache, &p.topic) {
                            continue;
                        }
                        if p.topic == status_topic {
                            // Home Assistant restarted: it subscribes to entity state after
                            // reading discovery, so republication waits a random 2-7 seconds,
                            // as Home Assistant recommends, to spread brokers' load.
                            if settings.discovery && p.payload.trim_ascii() == b"online".as_slice() {
                                let delay = 2000 + u64::from(rand::random::<u16>()) % 5000;
                                cache.birth_at=Some(tokio::time::Instant::now()+Duration::from_millis(delay));
                            }
                            continue;
                        }
                        if p.retain||p.payload.len()>256*1024||!crate::json_input::allowed(&p.payload){continue;}
                        let Ok(topic)=std::str::from_utf8(p.topic.as_bytes())else{continue;};
                        let Some((network,base))=bases.iter().find(|(_,b)|topic.starts_with(&format!("{b}/")))else{continue;};
                        let tail=&topic[base.len()+1..];
                        if let Some(operation)=tail.strip_prefix("bridge/request/") {
                            let parsed=if p.payload.is_empty()&&matches!(operation,"health_check"|"runtime"|"network/settings"|"coordinator_check"|"networkmap"|"restart"){Ok(json!(""))}else{serde_json::from_slice::<Value>(&p.payload)};
                            let payload=match parsed {
                                Ok(payload)=>payload,
                                Err(_)=>{
                                    publish(&client,&format!("{base}/bridge/response/{operation}"),crate::mqtt_management::response(json!({}),Some("invalid JSON management request"),Value::Null),false,QoS::AtLeastOnce).await;
                                    continue;
                                }
                            };
                            // A reply that could not be published waits for a fresh snapshot pass.
                            if management(&app,&client,*network,(topic,format!("{base}/bridge/response/{operation}"),operation),payload,&mut pending).await {
                                cache.cursor=None;
                            }
                        } else if let Some(target)=device_topic(tail) {
                            // While every management slot waits, commands are refused, not dropped.
                            if pending.len()>=256 {
                                command_refused(&client,*network,base,target.name,"too many management requests are waiting; the command was not sent").await;
                                continue;
                            }
                            let payload=match target.property {
                                // `<device>/set/<property>` carries the bare value, JSON or text.
                                Some(property)=>{
                                    let value=if target.verb=="get"{json!("")}else{serde_json::from_slice::<Value>(&p.payload).unwrap_or_else(|_|json!(String::from_utf8_lossy(&p.payload)))};
                                    json!({property:value})
                                }
                                None=>match serde_json::from_slice::<Value>(&p.payload){Ok(payload)=>payload,Err(_)=>json!(null)},
                            };
                            let name=target.name.to_owned();
                            match app.call("mqtt",Action::MqttCommand{network:*network,name:name.clone(),verb:target.verb.into(),payload,endpoint:target.endpoint}).await {
                                Err(error)=>command_refused(&client,*network,base,&name,&error.message).await,
                                Ok(reply)=>start_chain(&client,base,&mut cache,name,&reply).await,
                            }
                        }
                    }
                    None=>break,
                },
                changed=updates.changed(),if connected=>{
                    if changed.is_err(){break;}
                    update_model(&app,&client,&bases,&settings,&mut cache,&mut pending).await;
                },
                _=cleanup::wait(cache.retry_after.or_else(|| cache.cursor.is_none().then(|| tokio::time::Instant::now()+Duration::from_secs(1)))),if connected && (cache.cursor.is_none() || cache.retry_after.is_some())=>{
                    update_model(&app,&client,&bases,&settings,&mut cache,&mut pending).await;
                },
                _=cleanup::wait(cache.inventory_at),if connected && cache.inventory_at.is_some()=>{
                    cache.inventory_at=None;
                    cache.inventory_due=true;
                    update_model(&app,&client,&bases,&settings,&mut cache,&mut pending).await;
                },
                _=cleanup::wait(cache.birth_at),if connected && cache.birth_at.is_some()=>{
                    cache.birth_at=None;
                    cache.republish=true;
                    update_model(&app,&client,&bases,&settings,&mut cache,&mut pending).await;
                },
                _=cleanup::wait(cleanup_at),if connected && cleanup_at.is_some()=>{
                    cleanup::step(&app,&client,&mut cache).await;
                },
                _=cleanup::wait(health_at),if connected && cache.cursor.is_some() && health_at.is_some()=>{
                    health_at=None;
                    if let Some(health)=settings.health.as_ref().filter(|_|!cache.removed) {
                        let report=publication::health(&cache,&health.data_dir,&mut cpu);
                        publish(&client,&format!("{}/bridge/health",bases[&network]),report,true,QoS::AtLeastOnce).await;
                        health_at=Some(tokio::time::Instant::now()+health.every);
                    }
                },
                changed=log_lines.changed(),if connected && log_follow.is_some()=>{
                    if changed.is_err(){log_follow=None;continue;}
                    if let Some(follow)=log_follow.as_mut(){
                        follow.publish(&client,&bases[&network],network).await;
                    }
                }
            }
        }
    })
}
/// Where a network's `bridge/logging` publication continues in the recent daemon log.
struct LogFollow {
    access: crate::logging::ring::Access,
    epoch: Uuid,
    after: u64,
}
impl LogFollow {
    /// The MQTT principal's log access, after the newest line: like Zigbee2MQTT, the topic
    /// carries lines logged while the connector is connected. Without `diagnostics` access the
    /// topic stays silent.
    async fn start(app: &App) -> Option<Self> {
        let access = match app.call("mqtt", Action::LogAccess).await {
            Ok(value) => match serde_json::from_value(value) {
                Ok(access) => access,
                Err(error) => {
                    tracing::warn!(%error, "MQTT log access has an unexpected shape; bridge/logging is off");
                    return None;
                }
            },
            Err(error) => {
                tracing::info!(reason = %error.message, "MQTT principal cannot read logs; bridge/logging is off");
                return None;
            }
        };
        let (epoch, after) = crate::logging::ring::position();
        Some(Self {
            access,
            epoch,
            after,
        })
    }
    /// Publish this network's lines after the cursor, one page at a time; a gap (lines evicted
    /// before publication) is announced on `bridge/event`. The connector's own lines name their
    /// network, so they are among them.
    async fn publish(&mut self, client: &AsyncClient, base: &str, network: Uuid) {
        loop {
            let page = crate::logging::ring::read(
                &self.access,
                &crate::logging::ring::Query {
                    after: Some(self.after),
                    epoch: Some(self.epoch),
                    level: tracing::Level::TRACE,
                    network: Some(network),
                    limit: 128,
                    bytes: 240 * 1024,
                },
            );
            if page.gap {
                publish(
                    client,
                    &format!("{base}/bridge/event"),
                    json!({"type":"logging_gap","data":{"network_id":network}}),
                    false,
                    QoS::AtMostOnce,
                )
                .await;
            }
            self.epoch = page.epoch;
            self.after = page.next_after;
            for line in &page.lines {
                publish(
                    client,
                    &format!("{base}/bridge/logging"),
                    json!({"level":log_level(line.level),"message":&*line.message,"namespace":line.target}),
                    false,
                    QoS::AtMostOnce,
                )
                .await;
            }
            if !page.more {
                break;
            }
        }
    }
}
/// Zigbee2MQTT's level names.
fn log_level(level: tracing::Level) -> &'static str {
    match level {
        tracing::Level::ERROR => "error",
        tracing::Level::WARN => "warning",
        tracing::Level::INFO => "info",
        _ => "debug",
    }
}
/// Keep a group command's further operations until its first one finishes.
async fn start_chain(
    client: &AsyncClient,
    base: &str,
    cache: &mut Cache,
    name: String,
    reply: &Value,
) {
    let rest = serde_json::from_value::<std::collections::VecDeque<OperationRequest>>(
        reply["chain"].clone(),
    )
    .unwrap_or_default();
    if rest.is_empty() {
        return;
    }
    let Some(id) = reply["receipts"][0]["operation_id"]
        .as_str()
        .and_then(|id| id.parse::<Uuid>().ok())
    else {
        return;
    };
    if cache.chains.len() >= CHAINS {
        command_refused(
            client,
            cache.network,
            base,
            &name,
            "too many group commands are waiting; later properties of the message were not sent",
        )
        .await;
        return;
    }
    cache.chains.insert(id, Chain { name, rest });
}
/// Admit a chain's next operation; the rest waits for it in turn.
async fn next_in_chain(
    app: &App,
    client: &AsyncClient,
    base: &str,
    cache: &mut Cache,
    mut chain: Chain,
) {
    let Some(mut request) = chain.rest.pop_front() else {
        return;
    };
    request.request_id = Uuid::new_v4();
    request.admit_before = (chrono::Utc::now() + chrono::Duration::seconds(30))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    match app.call("mqtt", Action::Submit(request)).await {
        Err(error) => {
            command_refused(client, cache.network, base, &chain.name, &error.message).await
        }
        Ok(receipt) => {
            if let Some(id) = receipt["operation_id"]
                .as_str()
                .and_then(|id| id.parse::<Uuid>().ok())
                && !chain.rest.is_empty()
            {
                cache.chains.insert(id, chain);
            }
        }
    }
}
/// A refused `/set` or `/get`: a warning in the log and a non-retained `bridge/event` naming
/// the device as addressed and the reason, without the payload.
async fn command_refused(
    client: &AsyncClient,
    network: Uuid,
    base: &str,
    name: &str,
    reason: &str,
) {
    let device = crate::mqtt_model::shown(name);
    tracing::warn!(%network, device = %device, reason, "MQTT device command refused");
    publish(
        client,
        &format!("{base}/bridge/event"),
        json!({"type":"command_refused","data":{"friendly_name":device,"error":reason}}),
        false,
        QoS::AtLeastOnce,
    )
    .await;
}
/// A saved network's session ends: its bridge is offline, as its last will would say on a
/// lost connection, and a clean disconnect follows.
async fn close_saved(
    client: &AsyncClient,
    base: &str,
    connection: &mut tokio::sync::watch::Receiver<wire::Connection>,
) {
    publish(
        client,
        &format!("{base}/bridge/state"),
        json!({"state":"offline"}),
        true,
        QoS::AtLeastOnce,
    )
    .await;
    if client.disconnect().await.is_ok() {
        let _ = tokio::time::timeout(
            Duration::from_secs(5),
            connection.wait_for(|state| !state.ready),
        )
        .await;
    }
}
/// Clear the retained bridge information, then the bridge availability last, and disconnect
/// cleanly so the broker drops the last-will message instead of publishing it. The ledger has
/// removed a retained health report already.
async fn retire_bridge(
    client: &AsyncClient,
    base: &str,
    connection: &mut tokio::sync::watch::Receiver<wire::Connection>,
) {
    for topic in ["info", "state"] {
        let _ = client
            .publish(
                format!("{base}/bridge/{topic}"),
                QoS::AtLeastOnce,
                true,
                Vec::<u8>::new(),
            )
            .await;
    }
    if client.disconnect().await.is_ok() {
        let _ = tokio::time::timeout(
            Duration::from_secs(5),
            connection.wait_for(|state| !state.ready),
        )
        .await;
    }
}
fn overload(rejected: &mut u64, last: &mut Option<tokio::time::Instant>, network: Uuid) {
    *rejected = rejected.saturating_add(1);
    let now = tokio::time::Instant::now();
    if last.is_none_or(|at| now.duration_since(at) >= Duration::from_secs(5)) {
        tracing::warn!(
            %network,
            rejected = *rejected,
            "MQTT inbound capacity exhausted; rejecting excess broker traffic"
        );
        *rejected = 0;
        *last = Some(now);
    }
}
/// Admit one management request and drive it as far as it goes at once. True when its final
/// reply could not be published and waits for the next snapshot pass.
async fn management(
    app: &App,
    client: &AsyncClient,
    network: Uuid,
    (topic, response_topic, operation): (&str, String, &str),
    payload: Value,
    pending: &mut BTreeMap<Uuid, Pending>,
) -> bool {
    use crate::mqtt_management::{Request, response, transaction};
    let transaction = match transaction(&payload) {
        Ok(value) => value,
        Err(error) => {
            publish(
                client,
                &response_topic,
                response(json!({}), Some(&error.message), Value::Null),
                false,
                QoS::AtLeastOnce,
            )
            .await;
            return false;
        }
    };
    // The runtime summary and this network's settings are reads, answered directly rather
    // than as an operation.
    if operation == "runtime" || operation == "network/settings" {
        let (collection, id) = if operation == "runtime" {
            ("runtime", None)
        } else {
            ("network_settings", Some(network.to_string()))
        };
        let summary = if payload == json!("")
            || payload == json!({})
            || payload.get("transaction").is_some()
                && payload.as_object().is_some_and(|o| o.len() == 1)
        {
            app.call(
                "mqtt",
                Action::Query {
                    collection: collection.into(),
                    id,
                    limit: 1,
                    cursor: None,
                },
            )
            .await
        } else {
            Err(crate::model::ApiError::invalid(format!(
                "{operation} requests take no arguments"
            )))
        };
        let message = summary.as_ref().err().map(|e| e.message.clone());
        publish(
            client,
            &response_topic,
            response(
                summary.unwrap_or_else(|_| json!({})),
                message.as_deref(),
                transaction,
            ),
            false,
            QoS::AtLeastOnce,
        )
        .await;
        return false;
    }
    let request = match Request::parse(operation, &payload) {
        Ok(request) => request,
        Err(error) => {
            publish(
                client,
                &response_topic,
                response(json!({}), Some(&error.message), transaction),
                false,
                QoS::AtLeastOnce,
            )
            .await;
            return false;
        }
    };
    // Reads such as the network map and the coordinator check are answered from what the
    // gateway holds, without an operation.
    if request.query() {
        let answer = app
            .call(
                "mqtt",
                Action::MqttQuery {
                    network,
                    request: request.clone(),
                },
            )
            .await;
        let reply = match answer {
            Ok(data) => request.answer(data, transaction),
            Err(error) => response(json!({}), Some(&error.message), transaction),
        };
        // A network map can exceed an ordinary message, like the device inventory.
        if operation == "networkmap" {
            let delivered = match payload::encode(&reply, wire::INVENTORY_BYTES - 1024) {
                Ok(bytes) => client
                    .publish_inventory(response_topic.clone(), bytes)
                    .await
                    .is_ok(),
                Err(_) => false,
            };
            if !delivered {
                publish(
                    client,
                    &response_topic,
                    response(
                        json!({}),
                        Some("the network map exceeds the 4 MiB response limit"),
                        reply["transaction"].clone(),
                    ),
                    false,
                    QoS::AtLeastOnce,
                )
                .await;
            }
        } else {
            publish(client, &response_topic, reply, false, QoS::AtLeastOnce).await;
        }
        return false;
    }
    if pending.len() >= 256 {
        publish(
            client,
            &response_topic,
            response(
                json!({}),
                Some("pending MQTT management limit reached"),
                transaction,
            ),
            false,
            QoS::AtLeastOnce,
        )
        .await;
        return false;
    }
    let bytes = 1024
        + response_topic.capacity()
        + request.cost()
        + crate::mqtt_management::STEP_LIMIT as usize * 128
        + crate::app::scheduling::value_cost(&transaction);
    let Ok(permit) = app
        .outbound_bytes
        .clone()
        .try_acquire_many_owned(bytes as u32)
    else {
        publish(
            client,
            &response_topic,
            response(
                json!({}),
                Some("MQTT response buffers exhausted"),
                transaction,
            ),
            false,
            QoS::AtLeastOnce,
        )
        .await;
        return false;
    };
    let key = (!transaction.is_null())
        .then(|| hex::encode(Sha256::digest(format!("{topic}:{transaction}").as_bytes())));
    // An install code reaches the stored transaction digest only under the process key.
    let secret = matches!(request, Request::InstallCode(_));
    let digested = secret.then(|| json!(crate::install_code::digest(&payload)));
    let hashed = digested.as_ref().unwrap_or(&payload);
    let payload_hash = hex::encode(Sha256::digest(serde_json::to_vec(hashed).unwrap()));
    let entry = Pending {
        topic: response_topic,
        transaction,
        request,
        network,
        key,
        payload_hash,
        step: 0,
        detail: Value::Null,
        outcomes: vec![],
        reply: None,
        _permit: permit,
    };
    drive(app, client, entry, None, pending).await
}
/// Debug builds only: with `ZEESM_TEST_FAULT=mqtt.reply_connection_lost`, the first final reply
/// of a management request waits until the broker connection is lost (at most a minute), so
/// a test can drop the connection exactly as the reply is published.
#[cfg(debug_assertions)]
async fn reply_fault(client: &AsyncClient) {
    if crate::fault::fails_once("mqtt.reply_connection_lost") {
        tracing::warn!(
            "fault injection: a management reply waits until the broker connection is lost"
        );
        let mut connection = client.connection();
        if tokio::time::timeout(Duration::from_secs(60), connection.wait_for(|c| !c.ready))
            .await
            .is_err()
        {
            tracing::warn!("fault injection: the broker connection stayed up for a minute");
        }
    }
}
/// Run a management request from its current step: submit the step, follow steps that
/// complete at once, and park a queued or running step in `pending` until its outcome
/// arrives. `completed` is the outcome of the step that just finished, if any. True when the
/// final reply could not be published and waits in `pending` for the next snapshot pass.
async fn drive(
    app: &App,
    client: &AsyncClient,
    mut entry: Pending,
    mut completed: Option<Value>,
    pending: &mut BTreeMap<Uuid, Pending>,
) -> bool {
    use crate::mqtt_management::response;
    loop {
        if let Some(op) = completed.take() {
            let mut outcome = crate::mqtt_management::outcome(&op);
            outcome["detail"] = std::mem::take(&mut entry.detail);
            entry.request.record(&outcome["detail"]);
            entry.outcomes.push(outcome);
            // The application task refuses a step past the request's limit.
            if !entry.request.continues(entry.step, &op) {
                let reply = entry
                    .request
                    .response(&op, &entry.outcomes, entry.transaction.clone());
                #[cfg(debug_assertions)]
                reply_fault(client).await;
                if !publish(client, &entry.topic, reply.clone(), false, QoS::AtLeastOnce).await
                    && let Some(id) = op["operation_id"]
                        .as_str()
                        .and_then(|id| id.parse::<Uuid>().ok())
                {
                    // The connection went away or the reply did not fit the outbound budget:
                    // it waits for the next snapshot pass.
                    entry.reply = Some(reply);
                    pending.insert(id, entry);
                    return true;
                }
                return false;
            }
            entry.step += 1;
        }
        let key = entry.key.as_ref().map(|key| match entry.step {
            0 => key.clone(),
            step => format!("{key}:{step}"),
        });
        let accepted = app
            .call(
                "mqtt",
                Action::MqttManagement {
                    network: entry.network,
                    key,
                    payload_hash: entry.payload_hash.clone(),
                    request: entry.request.clone(),
                    step: entry.step,
                },
            )
            .await;
        let accepted = match accepted {
            Ok(accepted) => accepted,
            Err(error) => {
                let reply = entry
                    .request
                    .refused(&error.message, entry.transaction.clone());
                publish(client, &entry.topic, reply, false, QoS::AtLeastOnce).await;
                return false;
            }
        };
        // Nothing is left to do: the request's earlier steps make up its outcome.
        if accepted["done"] == true {
            let reply = entry
                .request
                .finished(&entry.outcomes, entry.transaction.clone());
            publish(client, &entry.topic, reply, false, QoS::AtLeastOnce).await;
            return false;
        }
        // A step that cannot run is a failed step; the request goes on.
        if accepted["skipped"] == true {
            entry.detail = accepted["detail"].clone();
            completed = Some(json!({"status":"failed","error":{"message":accepted["error"]}}));
            continue;
        }
        let Some(id) = accepted["operation_id"]
            .as_str()
            .and_then(|s| s.parse::<Uuid>().ok())
        else {
            publish(
                client,
                &entry.topic,
                response(
                    json!({}),
                    Some("service unavailable"),
                    entry.transaction.clone(),
                ),
                false,
                QoS::AtLeastOnce,
            )
            .await;
            return false;
        };
        entry.detail = accepted["detail"].clone();
        if ["queued", "running"].contains(&accepted["status"].as_str().unwrap_or("")) {
            pending.insert(id, entry);
            return false;
        }
        match app
            .call(
                "mqtt",
                Action::Query {
                    collection: "operations".into(),
                    id: Some(id.to_string()),
                    limit: 1,
                    cursor: None,
                },
            )
            .await
        {
            Ok(op) => completed = Some(op),
            Err(error) => {
                publish(
                    client,
                    &entry.topic,
                    response(json!({}), Some(&error.message), entry.transaction.clone()),
                    false,
                    QoS::AtLeastOnce,
                )
                .await;
                return false;
            }
        }
    }
}
pub(crate) fn envelope(kind: &str, id: &str, action: &str, arguments: Value) -> OperationRequest {
    OperationRequest {
        request_id: Uuid::new_v4(),
        admit_before: (chrono::Utc::now() + chrono::Duration::seconds(30))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        target: crate::model::Target {
            kind: kind.into(),
            id: id.into(),
        },
        action: action.into(),
        arguments,
        timeout_ms: 30000,
        expected_revision: None,
        confirm_within_ms: None,
    }
}
async fn publish(client: &AsyncClient, topic: &str, value: Value, retain: bool, qos: QoS) -> bool {
    if let Ok(bytes) = payload::encode(&value, 256 * 1024) {
        return client.publish(topic, qos, retain, bytes).await.is_ok();
    }
    false
}
