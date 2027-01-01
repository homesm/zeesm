//! Support discovery (`device.support.discover`): ask each listed server cluster for its
//! attributes and commands with the ZCL discovery commands, then read the attributes found.
//! Every request waits at most five seconds; a cluster that does not answer is recorded as
//! such and the next one is asked.
use super::{
    protocol::{Failure, Manager, NetworkSession},
    zcl,
};
use crate::radio::Command;
use serde_json::{Map, Value, json};
use std::time::Duration;

/// Pages of discovered attributes asked per cluster, and attributes per page.
const PAGES: usize = 4;
const PER_PAGE: u8 = 32;
/// Attributes read back per cluster.
const READS: usize = 64;
const REQUEST: Duration = Duration::from_secs(5);

struct Target {
    endpoint: u8,
    cluster: u16,
    manufacturer: Option<u16>,
}
fn targets(arguments: &Value) -> Result<Vec<Target>, Failure> {
    let list = arguments["targets"]
        .as_array()
        .filter(|t| !t.is_empty() && t.len() <= crate::support::DISCOVERY_CLUSTERS)
        .ok_or_else(|| Failure::rejected("invalid discovery targets"))?;
    list.iter()
        .map(|t| {
            let endpoint = t["endpoint"]
                .as_u64()
                .filter(|e| (1..=240).contains(e))
                .ok_or_else(|| Failure::rejected("invalid discovery endpoint"))?;
            let cluster = t["cluster"]
                .as_u64()
                .filter(|c| *c <= 0xffff)
                .ok_or_else(|| Failure::rejected("invalid discovery cluster"))?;
            let manufacturer = match &t["manufacturer"] {
                Value::Null => None,
                v => Some(
                    v.as_u64()
                        .filter(|c| *c <= 0xffff)
                        .ok_or_else(|| Failure::rejected("invalid manufacturer code"))?
                        as u16,
                ),
            };
            Ok(Target {
                endpoint: endpoint as u8,
                cluster: cluster as u16,
                manufacturer,
            })
        })
        .collect()
}
fn access_name(access: Option<u8>) -> Value {
    match access {
        None => Value::Null,
        Some(a) if a & 0x02 != 0 => json!("read_write"),
        Some(_) => json!("read"),
    }
}
impl<T: NetworkSession> Manager<'_, T> {
    pub async fn discover(&self, command: &Command) -> Result<Value, Failure> {
        let ieee = command
            .ieee
            .as_deref()
            .ok_or_else(|| Failure::rejected("missing IEEE"))?;
        let (address, _) = self.device(ieee)?;
        let targets = targets(&command.request.arguments)?;
        let total = targets.len() as u16;
        let deadline = || command.deadline.min(tokio::time::Instant::now() + REQUEST);
        let (mut attributes_found, mut commands_found, mut unanswered) = (0usize, 0usize, 0usize);
        let mut clusters = vec![];
        for (done, target) in targets.iter().enumerate() {
            let _ = self.events().try_send(crate::radio::Event::Progress {
                id: command.id,
                progress: crate::model::Progress {
                    stage: "discover".into(),
                    completed: done as u16,
                    total,
                },
            });
            let (endpoint, cluster, code) = (target.endpoint, target.cluster, target.manufacturer);
            let mut found: Vec<zcl::Discovered> = vec![];
            let mut extended = true;
            let mut status = "complete";
            let mut start = 0u16;
            let mut page = 0;
            while page < PAGES {
                let answer = self
                    .exchange(
                        address,
                        endpoint,
                        cluster,
                        |seq| {
                            zcl::discover_attributes_request(seq, extended, start, PER_PAGE, code)
                        },
                        deadline(),
                        Some(command.id),
                    )
                    .await;
                match answer {
                    Ok(packet) => match zcl::discovered_attributes(&packet) {
                        Ok((complete, records)) => {
                            let last = records.last().map(|r| r.id);
                            found.extend(records);
                            match last.and_then(|id| id.checked_add(1)) {
                                Some(next) if !complete => start = next,
                                _ => break,
                            }
                            page += 1;
                            if page == PAGES {
                                status = "partial";
                            }
                        }
                        Err(_) => {
                            status = "invalid_answer";
                            break;
                        }
                    },
                    // A device without the extended command refuses it: ask the basic one.
                    Err(Failure {
                        uncertain: false, ..
                    }) if extended => extended = false,
                    Err(Failure {
                        uncertain: false, ..
                    }) => {
                        status = "unsupported";
                        break;
                    }
                    Err(_) => {
                        status = "no_answer";
                        break;
                    }
                }
            }
            let mut received = vec![];
            let mut generated = vec![];
            let mut values = Map::new();
            if status == "no_answer" {
                unanswered += 1;
            } else {
                for (generated_side, list) in [(false, &mut received), (true, &mut generated)] {
                    let answer = self
                        .exchange(
                            address,
                            endpoint,
                            cluster,
                            |seq| {
                                zcl::discover_commands_request(
                                    seq,
                                    generated_side,
                                    0,
                                    PER_PAGE,
                                    code,
                                )
                            },
                            deadline(),
                            Some(command.id),
                        )
                        .await;
                    if let Ok(packet) = answer
                        && let Ok((_, ids)) = zcl::discovered_commands(&packet)
                    {
                        *list = ids;
                    }
                }
                let readable = found
                    .iter()
                    .filter(|a| a.access.is_none_or(|bits| bits & 0x01 != 0))
                    .map(|a| a.id)
                    .take(READS)
                    .collect::<Vec<_>>();
                for chunk in readable.chunks(crate::zcl_generic::READ_CHUNK) {
                    let answer = self
                        .exchange(
                            address,
                            endpoint,
                            cluster,
                            |seq| zcl::read_request_for(seq, chunk, code),
                            deadline(),
                            Some(command.id),
                        )
                        .await;
                    match answer {
                        Ok(packet) => match zcl::typed_attributes(&packet) {
                            Ok(read) => {
                                for (id, _, value) in read {
                                    values.insert(format!("0x{id:04x}"), value);
                                }
                            }
                            Err(error) => {
                                values.insert("invalid_answer".into(), json!(error.to_string()));
                            }
                        },
                        Err(Failure {
                            uncertain: true, ..
                        }) => break,
                        Err(_) => {}
                    }
                }
            }
            attributes_found += found.len();
            commands_found += received.len() + generated.len();
            clusters.push(json!({"endpoint":endpoint,"cluster":cluster,"manufacturer":code,"status":status,
                "attributes":found.iter().map(|a| json!({"id":a.id,"data_type":a.data_type,"access":access_name(a.access)})).collect::<Vec<_>>(),
                "commands_received":received,"commands_generated":generated,"values":values}));
        }
        Ok(json!({"source":self.backend_name(),"clusters":clusters,
            "summary":{"clusters":clusters.len(),"attributes":attributes_found,"commands":commands_found,"unanswered":unanswered}}))
    }
}
