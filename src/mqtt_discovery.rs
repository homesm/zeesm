//! Durable ownership of retained discovery topics. Loaded only by enabled MQTT.
use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;
#[path = "mqtt_availability.rs"]
mod availability;
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Ownership {
    pub resources: BTreeSet<Uuid>,
    pub unknown_networks: BTreeSet<Uuid>,
    /// Networks the ZHA connector does not share; filled from configuration, never stored.
    #[serde(default, skip_serializing)]
    pub unshared_networks: BTreeSet<Uuid>,
}
pub enum Request {
    OwnedComponents,
    /// Networks that still own retained discovery or availability topics.
    Networks,
    PlanAvailability {
        network: Uuid,
        topics: Vec<String>,
    },
    Plan {
        network: Uuid,
        topics: Vec<String>,
        owners: BTreeMap<String, Uuid>,
    },
    /// Retire the discovery and availability topics whose removal the broker echoed, each
    /// only while it is still stale in the generation it was planned in, in one transaction.
    ConfirmRemovals {
        network: Uuid,
        discovery: Vec<(String, Uuid)>,
        availability: Vec<(String, Uuid)>,
    },
}
/// Removals one confirmation may carry: the cleanup scheduler's in-flight topics.
pub const CONFIRM_LIMIT: usize = 8;
impl Request {
    pub fn network(&self) -> Option<Uuid> {
        match self {
            Self::Plan { network, .. }
            | Self::ConfirmRemovals { network, .. }
            | Self::PlanAvailability { network, .. } => Some(*network),
            Self::OwnedComponents | Self::Networks => None,
        }
    }
}
pub fn component(topic: &str) -> Option<Uuid> {
    if !valid(topic) {
        return None;
    }
    let key = topic.split('/').nth(2)?.strip_prefix("zeesm_")?;
    Uuid::parse_str(key.get(..36)?).ok()
}
/// Home Assistant discovery components the connector publishes; `device_automation` carries
/// device triggers.
pub const DOMAINS: [&str; 17] = [
    "binary_sensor",
    "button",
    "climate",
    "cover",
    "device_automation",
    "event",
    "fan",
    "light",
    "lock",
    "number",
    "scene",
    "select",
    "sensor",
    "siren",
    "switch",
    "text",
    "update",
];
/// A topic level of letters, digits, underscores and hyphens.
pub(crate) fn segment(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}
/// `<prefix>/<component>/zeesm_<object>/config`, or `<prefix>/<component>/<ieee>/<object>/config`
/// where a device keeps the discovery topic Zigbee2MQTT published its entity under
/// (`crate::identity_map`), under any valid discovery prefix: topics planned under an earlier
/// prefix stay valid until their removal is confirmed.
fn valid(topic: &str) -> bool {
    let parts = topic.split('/').collect::<Vec<_>>();
    let ieee = |p: &str| {
        p.len() == 18
            && p.starts_with("0x")
            && p[2..]
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    let object = match parts.as_slice() {
        [_, _, own, "config"] => own.starts_with("zeesm_") && segment(own),
        [_, _, node, own, "config"] => ieee(node) && segment(own),
        _ => false,
    };
    topic.len() <= 192
        && topic.is_ascii()
        && object
        && parts[0].len() <= 64
        && segment(parts[0])
        && DOMAINS.contains(&parts[1])
}
/// Whether the ledger accepts a discovery topic.
pub fn valid_topic(topic: &str) -> bool {
    valid(topic)
}
/// Only removal is allowed for a network that is no longer configured.
pub fn removal_only(request: &Request) -> bool {
    match request {
        Request::Plan { topics, .. } | Request::PlanAvailability { topics, .. } => {
            topics.is_empty()
        }
        Request::ConfirmRemovals { .. } => true,
        Request::OwnedComponents | Request::Networks => false,
    }
}
pub fn apply(conn: &mut Connection, request: Request) -> Result<Value> {
    if matches!(request, Request::Networks) {
        let mut networks = BTreeSet::new();
        for table in ["mqtt_discovery", "mqtt_availability"] {
            let exists: bool = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
                [table],
                |r| r.get(0),
            )?;
            if exists {
                let mut query =
                    conn.prepare(&format!("SELECT DISTINCT network FROM {table} LIMIT 64"))?;
                for row in query.query_map([], |r| r.get::<_, String>(0))? {
                    networks.insert(Uuid::parse_str(&row?)?);
                }
            }
        }
        return Ok(json!(networks));
    }
    if matches!(request, Request::PlanAvailability { .. }) {
        return availability::apply(conn, request);
    }
    if matches!(request, Request::OwnedComponents) {
        let exists:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='mqtt_discovery')",[],|r|r.get(0))?;
        if !exists {
            return Ok(json!(Ownership::default()));
        }
        let count: i64 = conn.query_row("SELECT count(*) FROM mqtt_discovery", [], |r| r.get(0))?;
        if count > 4 * 65536 {
            bail!("discovery ownership exceeds network budgets");
        }
        let has_owner:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('mqtt_discovery') WHERE name='resource_id')",[],|r|r.get(0))?;
        let mut query = conn.prepare(if has_owner {
            "SELECT DISTINCT network,resource_id FROM mqtt_discovery"
        } else {
            "SELECT DISTINCT network,NULL FROM mqtt_discovery"
        })?;
        let mut owned = Ownership::default();
        for row in query.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })? {
            let (network, resource) = row?;
            if let Some(resource) = resource {
                owned.resources.insert(Uuid::parse_str(&resource)?);
            } else {
                owned.unknown_networks.insert(Uuid::parse_str(&network)?);
            }
        }
        return Ok(json!(owned));
    }
    conn.execute_batch("CREATE TABLE IF NOT EXISTS mqtt_discovery (network TEXT NOT NULL, topic TEXT NOT NULL, generation TEXT NOT NULL, stale INTEGER NOT NULL, PRIMARY KEY(network,topic));")?;
    let has_owner: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('mqtt_discovery') WHERE name='resource_id')",
        [],
        |r| r.get(0),
    )?;
    if !has_owner {
        conn.execute_batch("ALTER TABLE mqtt_discovery ADD COLUMN resource_id TEXT")?;
    }
    match request {
        Request::OwnedComponents | Request::Networks | Request::PlanAvailability { .. } => {
            unreachable!()
        }
        Request::Plan {
            network,
            topics,
            owners,
        } => {
            if topics.len() > 32768
                || owners.len() != topics.len()
                || topics.iter().any(|t| !valid(t) || !owners.contains_key(t))
            {
                bail!("MQTT discovery topic quota or namespace violated");
            }
            let generation = Uuid::new_v4();
            let tx = conn.transaction()?;
            let network = network.to_string();
            tx.execute(
                "UPDATE mqtt_discovery SET stale=1,generation=?2 WHERE network=?1",
                params![network, generation.to_string()],
            )?;
            {
                let mut insert=tx.prepare("INSERT INTO mqtt_discovery(network,topic,generation,stale,resource_id) VALUES(?1,?2,?3,0,?4) ON CONFLICT(network,topic) DO UPDATE SET generation=excluded.generation,stale=0,resource_id=excluded.resource_id")?;
                for topic in topics {
                    insert.execute(params![
                        network,
                        topic,
                        generation.to_string(),
                        owners[&topic].to_string()
                    ])?;
                }
            }
            let count: i64 = tx.query_row(
                "SELECT count(*) FROM mqtt_discovery WHERE network=?1",
                [&network],
                |r| r.get(0),
            )?;
            if count > 65536 {
                bail!("MQTT pending discovery cleanup quota reached");
            }
            let oversized:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM mqtt_discovery WHERE network=?1 AND length(CAST(topic AS BLOB))>192)",[&network],|r|r.get(0))?;
            if oversized {
                bail!("stored discovery topic exceeds bounds");
            }
            let stale = {
                let mut query = tx.prepare(
                    "SELECT topic FROM mqtt_discovery WHERE network=?1 AND stale=1 ORDER BY topic",
                )?;
                query
                    .query_map([&network], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?
            };
            if stale.iter().any(|topic| !valid(topic)) {
                bail!("stored discovery topic is outside the managed namespace");
            }
            tx.commit()?;
            Ok(json!({"generation":generation,"stale":stale}))
        }
        Request::ConfirmRemovals {
            network,
            discovery,
            availability,
        } => {
            let count = discovery.len() + availability.len();
            if count == 0
                || count > CONFIRM_LIMIT
                || discovery.iter().any(|(t, _)| !valid(t))
                || availability.iter().any(|(t, _)| !availability::valid(t))
            {
                bail!("invalid retained-topic removal batch");
            }
            availability::table(conn)?;
            let n = network.to_string();
            let tx = conn.transaction()?;
            let mut resources = BTreeSet::new();
            let mut unknown_removed = false;
            for (topic, generation) in discovery {
                let g = generation.to_string();
                let resource:Option<Option<String>>=tx.query_row("SELECT resource_id FROM mqtt_discovery WHERE network=?1 AND topic=?2 AND generation=?3 AND stale=1",params![n,topic,g],|r|r.get(0)).optional()?;
                match resource {
                    Some(Some(id)) => {
                        resources.insert(id);
                    }
                    Some(None) => unknown_removed = true,
                    None => {}
                }
                tx.execute("DELETE FROM mqtt_discovery WHERE network=?1 AND topic=?2 AND generation=?3 AND stale=1",params![n,topic,g])?;
            }
            for (topic, generation) in availability {
                tx.execute("DELETE FROM mqtt_availability WHERE network=?1 AND topic=?2 AND generation=?3 AND stale=1",params![n,topic,generation.to_string()])?;
            }
            let unknown:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM mqtt_discovery WHERE network=?1 AND resource_id IS NULL)",[&n],|r|r.get(0))?;
            let cleared_unknown = (unknown_removed && !unknown).then_some(network);
            tx.commit()?;
            Ok(json!({"resources":resources,"cleared_unknown_network":cleared_unknown}))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn topic(i: u8) -> String {
        format!("homeassistant/switch/zeesm_{i:02}/config")
    }
    fn plan(conn: &mut Connection, network: Uuid, topics: &[String]) -> Uuid {
        let owners = topics.iter().map(|t| (t.clone(), Uuid::nil())).collect();
        let value = apply(
            conn,
            Request::Plan {
                network,
                topics: topics.to_vec(),
                owners,
            },
        )
        .unwrap();
        serde_json::from_value(value["generation"].clone()).unwrap()
    }
    fn rows(conn: &Connection) -> Vec<String> {
        let mut q = conn
            .prepare("SELECT topic FROM mqtt_discovery ORDER BY topic")
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    #[test]
    fn the_namespace_holds_every_component_under_any_valid_prefix_and_nothing_else() {
        for topic in [
            "homeassistant/switch/zeesm_x/config",
            "ha/light/zeesm_a-b_light/config",
            "custom_prefix/device_automation/zeesm_r_action_on/config",
            "homeassistant/update/zeesm_r_update/config",
            // A device keeping the topics Zigbee2MQTT published its entities under.
            "homeassistant/sensor/0x00158d0001020304/temperature/config",
            "homeassistant/device_automation/0x00158d0001020304/action_single/config",
        ] {
            assert!(valid(topic), "{topic}");
        }
        for topic in [
            "homeassistant/vacuum/zeesm_x/config",
            "homeassistant/switch/other_x/config",
            "homeassistant/switch/node/zeesm_x/config",
            "homeassistant/sensor/0x00158D0001020304/temperature/config",
            "homeassistant/sensor/0x00158d00010203/temperature/config",
            "homeassistant/sensor/0x00158d0001020304/temp+/config",
            "homeassistant/sensor/0x00158d0001020304/a/b/config",
            "home assistant/switch/zeesm_x/config",
            "homeassistant/switch/zeesm_x/state",
            "homeassistant/switch/zeesm_+/config",
            "/switch/zeesm_x/config",
        ] {
            assert!(!valid(topic), "{topic}");
        }
        let long = format!("{}/switch/zeesm_x/config", "p".repeat(65));
        assert!(!valid(&long));
        let longest = format!("{}/sensor/zeesm_{}/config", "p".repeat(64), "o".repeat(107));
        assert_eq!(longest.len(), 192);
        assert!(valid(&longest));
        assert!(!valid(&longest.replace("zeesm_o", "zeesm_oo")));
    }

    #[test]
    fn retained_device_topics_are_availability_state_light_endpoints_groups_and_health() {
        for topic in [
            "zeesm/n/0x00124b0000000001/availability",
            "zeesm/n/0x00124b0000000001",
            "zeesm/n/0x00124b0000000001/2",
            "zeesm/n/42",
            "zigbee2mqtt/65527",
            "zeesm/n/bridge/health",
        ] {
            assert!(availability::valid(topic), "{topic}");
        }
        for topic in [
            "zeesm/n/0x00124b0000000001/02",
            "zeesm/n/65528",
            "zeesm/n/0",
            "zeesm/n/kitchen",
            "zeesm/n/0x00124b0000000001/set",
            "0x00124b0000000001",
            "zeesm/+/0x00124b0000000001",
            "zeesm/n/bridge/info",
            "bridge/health",
            "zeesm/#/bridge/health",
        ] {
            assert!(!availability::valid(topic), "{topic}");
        }
    }

    #[test]
    fn a_batch_retires_only_topics_still_stale_in_their_generation() {
        let mut conn = Connection::open_in_memory().unwrap();
        let network = Uuid::new_v4();
        let all = (0..4).map(topic).collect::<Vec<_>>();
        let first = plan(&mut conn, network, &all);
        // Topics 2 and 3 are no longer desired.
        let second = plan(&mut conn, network, &all[..2]);
        let confirm = |discovery: Vec<(String, Uuid)>| Request::ConfirmRemovals {
            network,
            discovery,
            availability: vec![],
        };
        // An older generation and a desired topic are never removed.
        apply(
            &mut conn,
            confirm(vec![(all[2].clone(), first), (all[0].clone(), second)]),
        )
        .unwrap();
        assert_eq!(rows(&conn), all);
        // The current generation retires both stale topics in one commit.
        let result = apply(
            &mut conn,
            confirm(vec![(all[2].clone(), second), (all[3].clone(), second)]),
        )
        .unwrap();
        assert_eq!(rows(&conn), all[..2].to_vec());
        assert_eq!(result["resources"], json!([Uuid::nil()]));
        // Batches are bounded and stay in the managed namespace.
        let many = (0..9).map(|i| (topic(i), second)).collect();
        assert!(apply(&mut conn, confirm(many)).is_err());
        assert!(apply(&mut conn, confirm(vec![("other/topic".into(), second)])).is_err());
        assert!(apply(&mut conn, confirm(vec![])).is_err());
    }
}
