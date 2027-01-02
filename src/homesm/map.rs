//! A network's map on HomeSM's request (`docs/homesm-module.md`, "A network's map"):
//! `operation.start` with `network_map` and the network's id in `options.network`, as zeesm's
//! `network.map.scan` (the coordinator and every router give their neighbour tables), then its
//! `topology` read, sent back as HomeSM's map. Each neighbour a table lists is a link from the
//! device that gave the table to the one it lists, the coordinator being the network's radio
//! (`coordinator`, as the network report names it) and every other device its IEEE address,
//! HomeSM's id of it. What a table says the neighbour is to its source (zeesm's
//! [`crate::topology::relationship`]) is the link's relation in HomeSM's words.

use super::setup::Context;
use homesm_protocol::{MAX_MAP_LINKS, MapEnd, MapLink, NetworkMap};
use serde_json::{Value, json};
use uuid::Uuid;

/// The longest a map takes: zeesm's web UI gives `network.map.scan` two minutes.
pub(super) const MAP_MS: u64 = 120_000;

/// The radio's id in the network report.
pub(super) const RADIO: &str = "coordinator";

/// The relation of a neighbour to the device that lists it, in HomeSM's words; zeesm's
/// "unauthenticated child" is none of them.
fn relation(code: Option<u64>) -> Option<String> {
    let code = u8::try_from(code?).ok()?;
    match crate::topology::relationship(code)? {
        r @ ("parent" | "child" | "sibling" | "none" | "previous_child") => Some(r.to_owned()),
        _ => None,
    }
}

/// The links of zeesm's topology pages, and whether the map is incomplete: a device that did
/// not answer, a scan zeesm cut short, or more links than HomeSM takes.
pub(super) fn links(pages: &[Value], coordinator: Option<&str>) -> (Vec<MapLink>, bool) {
    let end = |ieee: &str| {
        if coordinator.is_some_and(|c| c.eq_ignore_ascii_case(ieee)) {
            MapEnd::Radio(RADIO.to_owned())
        } else {
            MapEnd::Device(ieee.to_ascii_lowercase())
        }
    };
    let mut truncated = pages
        .iter()
        .any(|p| p["kind"] == "summary" && p["truncated"] == true);
    let mut out = Vec::new();
    for o in pages
        .iter()
        .filter(|p| p["kind"] == "neighbors")
        .map(|p| &p["observation"])
    {
        let Some(source) = o["source_ieee"].as_str() else {
            continue;
        };
        if o["error"].is_string() {
            truncated = true;
            continue;
        }
        for n in o["neighbors"].as_array().into_iter().flatten() {
            let Some(ieee) = n["ieee"].as_str() else {
                continue;
            };
            if out.len() == MAX_MAP_LINKS {
                truncated = true;
                break;
            }
            out.push(
                MapLink::new(end(source), end(ieee))
                    .lqi(n["lqi"].as_u64().and_then(|q| u8::try_from(q).ok()))
                    .relation(relation(n["relationship"].as_u64())),
            );
        }
    }
    (out, truncated)
}

/// Reads the network's map: zeesm's scan, then its topology. A failure is why, in plain words.
pub(super) async fn read(
    ctx: &Context,
    network: Uuid,
    coordinator: Option<&str>,
) -> Result<(NetworkMap, String), String> {
    let done = ctx
        .run(network, "network.map.scan", json!({}), MAP_MS)
        .await?;
    let pages = ctx.list("topology", Some(network.to_string())).await?;
    let (links, truncated) = links(&pages, coordinator);
    let read_at = pages
        .iter()
        .find(|p| p["kind"] == "summary")
        .and_then(|p| p["completed_at"].as_str())
        .and_then(homesm_base::time::parse_rfc3339)
        .unwrap_or_else(homesm_base::time::now_ms);
    let routers = done["result"]["routers_queried"].as_u64().unwrap_or(0);
    let evidence = format!(
        "zeesm read the neighbour tables of {routers} of the network's routers and its coordinator: {} links.",
        links.len()
    );
    Ok((
        NetworkMap::new(read_at, links).truncated(truncated),
        evidence,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neighbour_tables_become_links() {
        let page = |source: &str, neighbors: Value, error: Option<&str>| json!({"kind": "neighbors", "observation": {"source_ieee": source, "neighbors": neighbors, "error": error}});
        let pages = vec![
            json!({"kind": "summary", "truncated": false, "completed_at": "2026-11-10T18:20:00Z"}),
            page(
                "0x00124B0000000001",
                json!([{"ieee": "0x000b57fffe8a1c22", "lqi": 212, "relationship": 1, "device_type": 1}]),
                None,
            ),
            page(
                "0x000b57fffe8a1c22",
                json!([
                    {"ieee": "0x00124b0000000001", "lqi": 205, "relationship": 0, "device_type": 0},
                    {"ieee": "0x00158d0001a2b3c4", "lqi": 96, "relationship": 5, "device_type": 2}
                ]),
                None,
            ),
        ];
        let (links, truncated) = links(&pages, Some("0x00124b0000000001"));
        assert!(!truncated);
        assert_eq!(links.len(), 3);
        assert_eq!(
            links[0].from,
            MapEnd::Radio(RADIO.into()),
            "the coordinator, in any case"
        );
        assert_eq!(links[0].to, MapEnd::Device("0x000b57fffe8a1c22".into()));
        assert_eq!(
            (links[0].lqi, links[0].relation.as_deref()),
            (Some(212), Some("child"))
        );
        assert_eq!(
            (links[1].to.clone(), links[1].relation.as_deref()),
            (MapEnd::Radio(RADIO.into()), Some("parent"))
        );
        assert_eq!(
            links[2].relation, None,
            "an unauthenticated child is none of HomeSM's relations"
        );
        // A router that did not answer: the map is incomplete.
        let mut more = pages.clone();
        more.push(page("0x000b57fffe8a1c23", json!([]), Some("unreachable")));
        assert!(links_of(&more).1);
    }

    fn links_of(pages: &[Value]) -> (Vec<MapLink>, bool) {
        links(pages, None)
    }
}
