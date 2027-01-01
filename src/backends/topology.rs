//! Original ZDO Management LQI decoding from the published Silicon Labs wire description.
//! No reference-project implementation is imported.
use super::protocol::{Failure, Manager, NetworkSession, ZdoRequest};
use crate::{
    model::{Progress, now},
    radio::{Command, Event},
    topology::{Neighbor, Page},
};
use serde_json::{Value, json};
use std::collections::{BTreeSet, VecDeque};
use tokio::time::{Duration, Instant};

fn decode(
    bytes: &[u8],
    index: u8,
    expected_total: Option<u8>,
    pan: u64,
    source: &str,
    address: u16,
) -> Result<(Page, u8), Failure> {
    if bytes.len() < 4
        || bytes[0] != 0
        || bytes[2] != index
        || expected_total.is_some_and(|n| n != bytes[1])
        || bytes[3] as usize > crate::topology::MAX_NEIGHBORS_PER_PAGE
        || bytes.len() != 4 + 22 * bytes[3] as usize
        || index as usize + bytes[3] as usize > bytes[1] as usize
        || bytes[3] == 0 && index != bytes[1]
    {
        return Err(Failure::rejected("inconsistent neighbor table page"));
    }
    let mut neighbors = vec![];
    let mut seen = BTreeSet::new();
    for entry in bytes[4..].as_chunks::<22>().0 {
        let extended = u64::from_le_bytes(entry[..8].try_into().unwrap());
        let id = u64::from_le_bytes(entry[8..16].try_into().unwrap());
        let nwk = u16::from_le_bytes(entry[16..18].try_into().unwrap());
        if id == 0 || id == u64::MAX || nwk >= 0xfff8 || !seen.insert(id) {
            return Err(Failure::rejected("invalid neighbor table identity"));
        }
        if extended != pan {
            continue;
        }
        neighbors.push(Neighbor {
            ieee: format!("0x{id:016x}"),
            address: nwk,
            device_type: entry[18] & 3,
            relationship: (entry[18] >> 4) & 7,
            depth: entry[20],
            lqi: entry[21],
        });
    }
    Ok((
        Page {
            source_ieee: source.into(),
            source_address: address,
            observed_at: now(),
            start_index: index,
            total: bytes[1],
            neighbors,
            error: None,
        },
        bytes[3],
    ))
}
impl<T: NetworkSession> Manager<'_, T> {
    pub(super) async fn topology_scan(&self, command: &Command) -> Result<Value, Failure> {
        let args = &command.request.arguments;
        let source = args["coordinator_ieee"]
            .as_str()
            .filter(|s| crate::topology::ieee(s))
            .ok_or_else(|| Failure::rejected("coordinator identity missing"))?;
        let pan = args["extended_pan_id"]
            .as_str()
            .and_then(|s| u64::from_str_radix(s.trim_start_matches("0x"), 16).ok())
            .ok_or_else(|| Failure::rejected("network identity missing"))?;
        let nodes = args["max_nodes"]
            .as_u64()
            .filter(|n| *n <= 1001 && *n > 0)
            .ok_or_else(|| Failure::rejected("invalid scan bound"))? as usize;
        let max_edges = args["max_edges"]
            .as_u64()
            .filter(|n| *n <= 4096 && *n > 0)
            .ok_or_else(|| Failure::rejected("invalid scan bound"))?
            as usize;
        let mut queue = VecDeque::from([(source.to_owned(), 0u16)]);
        let mut scheduled = BTreeSet::from([source.to_owned()]);
        let mut completed = 0u16;
        let mut edges = 0usize;
        let mut failures = 0usize;
        let mut truncated = false;
        self.events()
            .send(Event::Transmitted {
                id: command.id,
                network: self.network_id(),
            })
            .await
            .map_err(Failure::unknown)?;
        while let Some((source, address)) = queue.pop_front() {
            if Instant::now() >= command.deadline || edges >= max_edges {
                truncated = true;
                break;
            }
            let mut index = 0u8;
            let mut total = None;
            let mut source_seen = BTreeSet::new();
            loop {
                let expires = command
                    .deadline
                    .min(Instant::now() + Duration::from_secs(3));
                let response = self
                    .zdo_request(
                        ZdoRequest {
                            ieee: Some(source.clone()),
                            address,
                            cluster: 0x31,
                            payload: vec![index],
                        },
                        expires,
                    )
                    .await;
                let parsed = response.and_then(|p| decode(&p, index, total, pan, &source, address));
                let (mut page, count) = match parsed {
                    Ok(value) => value,
                    Err(_) => {
                        failures += 1;
                        self.events()
                            .send(Event::TopologyPage {
                                network: self.network_id(),
                                id: command.id,
                                page: Page {
                                    source_ieee: source.clone(),
                                    source_address: address,
                                    observed_at: now(),
                                    start_index: 0,
                                    total: 0,
                                    neighbors: vec![],
                                    error: Some("unreachable".into()),
                                },
                            })
                            .await
                            .map_err(Failure::unknown)?;
                        break;
                    }
                };
                total = Some(page.total);
                if page
                    .neighbors
                    .iter()
                    .any(|n| !source_seen.insert(n.ieee.clone()))
                {
                    failures += 1;
                    truncated = true;
                    break;
                }
                if page.neighbors.len() > max_edges - edges {
                    page.neighbors.truncate(max_edges - edges);
                    truncated = true
                }
                for neighbor in &page.neighbors {
                    if neighbor.device_type == 1 && !scheduled.contains(&neighbor.ieee) {
                        if scheduled.len() >= nodes {
                            truncated = true;
                            continue;
                        }
                        scheduled.insert(neighbor.ieee.clone());
                        queue.push_back((neighbor.ieee.clone(), neighbor.address));
                    }
                }
                edges += page.neighbors.len();
                self.events()
                    .send(Event::TopologyPage {
                        network: self.network_id(),
                        id: command.id,
                        page,
                    })
                    .await
                    .map_err(Failure::unknown)?;
                let next = index as usize + count as usize;
                if edges >= max_edges && next < total.unwrap() as usize {
                    truncated = true;
                }
                if next == total.unwrap() as usize || edges >= max_edges {
                    break;
                }
                index = next as u8;
            }
            completed += 1;
            self.events()
                .send(Event::Progress {
                    id: command.id,
                    progress: Progress {
                        stage: "reading_neighbor_tables".into(),
                        completed,
                        total: scheduled.len() as u16,
                    },
                })
                .await
                .map_err(Failure::unknown)?;
        }
        Ok(
            json!({"source":self.backend_name(),"topology_scan":true,"routers_queried":completed,"links_observed":edges,"failed_nodes":failures,"truncated":truncated,"coverage":"partial"}),
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn neighbor_pages_validate_wire_lengths_counts_progress_and_decode_directional_facts() {
        let mut wire = vec![0, 1, 0, 1];
        wire.extend(123u64.to_le_bytes());
        wire.extend(456u64.to_le_bytes());
        wire.extend(12u16.to_le_bytes());
        wire.extend([0x15, 1, 2, 201]);
        let (page, count) = decode(&wire, 0, None, 123, "0x0000000000000001", 0).unwrap();
        assert_eq!(count, 1);
        assert_eq!(page.neighbors[0].lqi, 201);
        assert_eq!(page.neighbors[0].relationship, 1);
        assert_eq!(page.neighbors[0].device_type, 1);
        assert_eq!(
            decode(&wire, 0, None, 124, "0x0000000000000001", 0)
                .unwrap()
                .0
                .neighbors
                .len(),
            0
        );
        assert!(decode(&wire, 1, None, 123, "0x0000000000000001", 0).is_err());
        assert!(decode(&wire, 0, Some(2), 123, "0x0000000000000001", 0).is_err());
        wire.pop();
        assert!(decode(&wire, 0, None, 123, "0x0000000000000001", 0).is_err());
        assert!(decode(&[0, 1, 0, 0], 0, None, 123, "0x0000000000000001", 0).is_err());
    }
}
