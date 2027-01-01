//! Network checkup: plain advice for one network, computed on request from facts the
//! gateway already holds: device availability, the last-hop reception of each device's
//! frames, how often each device went offline since the gateway started and the saved
//! network map. It sends nothing to the radio and keeps nothing. Every rule is
//! deterministic, bounded and linear in the number of devices plus map links. A finding
//! carries a stable code, a severity, parameters and the affected devices; clients word
//! it from the code, so translations stay with the client.
use crate::{device_signal, radio::Link, topology};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};
use std::{cmp::Ordering, collections::HashMap};
use uuid::Uuid;

/// Devices named in one finding; its `count` still states the total.
pub const MAX_LISTED: usize = 10;
/// Routers named by `single_parent`, those carrying the most end devices first.
pub const MAX_PARENTS: usize = 5;
/// Findings in one checkup. The rules produce at most 14, so this bound is a safeguard.
pub const MAX_FINDINGS: usize = 16;
/// End devices whose only observed parent is the same router before it is named.
pub const SINGLE_PARENT_CHILDREN: usize = 3;
/// Online-to-offline transitions since the gateway started that make a device unstable.
pub const UNSTABLE_OFFLINE: u16 = 3;
/// Battery devices per router the map observed before `few_routers` suggests another.
pub const BATTERY_PER_ROUTER: usize = 8;
/// Fewest battery devices for which `few_routers` gives advice.
pub const FEW_ROUTERS_BATTERY: usize = 3;
/// Age of the saved map, in seconds, after which a fresh scan is suggested (seven days).
pub const MAP_OLD_SECONDS: i64 = 7 * 24 * 60 * 60;

// ZDO Mgmt_Lqi_rsp neighbor table record values (Zigbee specification): device type 1 is
// a router and 2 an end device; relationship 1 means the neighbor is the reporting node's
// child.
const ROUTER: u8 = 1;
const END_DEVICE: u8 = 2;
const CHILD: u8 = 1;

const ATTENTION: &str = "attention";
const TIP: &str = "tip";
const GOOD: &str = "good";

/// One device the caller may see. Names are untrusted device data and pass through as text.
pub struct Device<'a> {
    pub id: Uuid,
    pub name: &'a str,
    pub ieee: Option<&'a str>,
    pub availability: &'a str,
    /// The device has a battery capability: it sleeps and never relays for others.
    pub battery: bool,
    /// Last-hop reception of the most recent frame that carried it; `None` when unheard.
    pub link: Option<Link>,
    /// Online-to-offline transitions since the gateway started.
    pub offline_count: u16,
}
pub struct Input<'a> {
    pub network: Uuid,
    pub network_state: &'a str,
    /// The caller may see every device of the network. Map-based rules need it, as reading
    /// the map does; otherwise only the caller's own devices are checked.
    pub whole_network: bool,
    /// The devices of this network that the caller may see; nothing else is named or counted.
    pub devices: Vec<Device<'a>>,
    pub map: Option<&'a topology::Data>,
    pub now: DateTime<Utc>,
}

/// Run every rule and return the checkup record of `GET /api/v1/networks/{id}/checkup`.
pub fn check(input: &Input) -> Value {
    let devices = &input.devices;
    let mut findings = Vec::new();
    if input.network_state != "ready" {
        let params = json!({"state":input.network_state});
        findings.push(finding("network_not_running", ATTENTION, params, vec![]));
    }
    offline_now(devices, &mut findings);
    unstable_devices(devices, &mut findings);
    weak_signals(devices, &mut findings);
    let map = input.map.filter(|_| input.whole_network);
    let age = map.map(|map| map_age(map, input.now));
    if let Some(map) = map {
        map_rules(devices, map, &mut findings);
    }
    if input.whole_network {
        let stale = match age {
            None => Some(json!({"map":"missing"})),
            // A completion time that cannot be read counts as old.
            Some(age) if age.is_none_or(|age| age > MAP_OLD_SECONDS) => {
                Some(json!({"map":"old","age_seconds":age}))
            }
            Some(_) => None,
        };
        if let Some(params) = stale {
            findings.push(finding("stale_or_missing_map", TIP, params, vec![]));
        }
    }
    if !findings.iter().any(|f| f["severity"] == ATTENTION) {
        let params = json!({"devices":devices.len()});
        findings.insert(0, finding("all_good", GOOD, params, vec![]));
    }
    let truncated = findings.len() > MAX_FINDINGS;
    findings.truncate(MAX_FINDINGS);
    let attention = findings
        .iter()
        .filter(|f| f["severity"] == ATTENTION)
        .count();
    let tips = findings.iter().filter(|f| f["severity"] == TIP).count();
    json!({
        "network_id":input.network,
        "checked_at":input.now.to_rfc3339_opts(SecondsFormat::Millis, true),
        "scope":if input.whole_network {"network"} else {"devices"},
        "devices":devices.len(),
        "map_completed_at":map.map(|m| m.completed_at.as_str()),
        "map_age_seconds":age.flatten(),
        "attention":attention,
        "tips":tips,
        "findings":findings,
        "truncated":truncated,
    })
}

/// Seconds since the map scan completed, or `None` when its time cannot be read.
fn map_age(map: &topology::Data, now: DateTime<Utc>) -> Option<i64> {
    let at = DateTime::parse_from_rfc3339(&map.completed_at).ok()?;
    Some((now - at.with_timezone(&Utc)).num_seconds().max(0))
}
fn finding(code: &str, severity: &str, params: Value, resources: Vec<Value>) -> Value {
    json!({"code":code,"severity":severity,"params":params,"resources":resources})
}
fn reference(device: &Device) -> Value {
    json!({"id":device.id,"name":device.name})
}
fn by_name(a: &Device, b: &Device) -> Ordering {
    a.name.cmp(b.name).then(a.id.cmp(&b.id))
}
fn named(a: &&Device, b: &&Device) -> Ordering {
    by_name(a, b)
}
fn most_offline(a: &&Device, b: &&Device) -> Ordering {
    let more = b.offline_count.cmp(&a.offline_count);
    more.then_with(|| by_name(a, b))
}
fn weakest(a: &(&Device, Link), b: &(&Device, Link)) -> Ordering {
    let weaker = (a.1.lqi, a.1.rssi).cmp(&(b.1.lqi, b.1.rssi));
    weaker.then_with(|| by_name(a.0, b.0))
}
fn weak_link(link: Option<Link>) -> Option<Link> {
    link.filter(|link| device_signal::quality(*link) == "weak")
}
/// The first `limit` items in `order`, sorted: a linear-time selection followed by sorting
/// at most `limit` items.
fn first<T>(mut items: Vec<T>, limit: usize, mut order: impl FnMut(&T, &T) -> Ordering) -> Vec<T> {
    if items.len() > limit {
        if limit == 0 {
            return vec![];
        }
        items.select_nth_unstable_by(limit - 1, &mut order);
        items.truncate(limit);
    }
    items.sort_by(&mut order);
    items
}

/// Devices offline now, worded separately for plugged-in and battery devices.
fn offline_now(devices: &[Device], findings: &mut Vec<Value>) {
    for (power, battery) in [("mains", false), ("battery", true)] {
        let offline = devices
            .iter()
            .filter(|d| d.availability == "offline" && d.battery == battery)
            .collect::<Vec<_>>();
        if offline.is_empty() {
            continue;
        }
        let params = json!({"power":power,"count":offline.len()});
        let listed = first(offline, MAX_LISTED, named);
        let resources = listed.into_iter().map(reference).collect();
        findings.push(finding("offline_now", ATTENTION, params, resources));
    }
}

/// Devices that went offline at least `UNSTABLE_OFFLINE` times since the gateway started,
/// most often first.
fn unstable_devices(devices: &[Device], findings: &mut Vec<Value>) {
    let unstable = devices
        .iter()
        .filter(|d| d.offline_count >= UNSTABLE_OFFLINE)
        .collect::<Vec<_>>();
    if unstable.is_empty() {
        return;
    }
    let params = json!({"count":unstable.len()});
    let resources = first(unstable, MAX_LISTED, most_offline)
        .into_iter()
        .map(|d| json!({"id":d.id,"name":d.name,"offline_count":d.offline_count}))
        .collect();
    findings.push(finding("unstable_device", ATTENTION, params, resources));
}

/// Devices whose most recent last-hop reception rates weak under the shared rating,
/// weakest first.
fn weak_signals(devices: &[Device], findings: &mut Vec<Value>) {
    let weak = devices
        .iter()
        .filter_map(|d| Some((d, weak_link(d.link)?)))
        .collect::<Vec<_>>();
    if weak.is_empty() {
        return;
    }
    let params = json!({"count":weak.len()});
    let resources = first(weak, MAX_LISTED, weakest)
        .into_iter()
        .map(|(d, link)| json!({"id":d.id,"name":d.name,"lqi":link.lqi,"rssi":link.rssi}))
        .collect();
    findings.push(finding("weak_signal", ATTENTION, params, resources));
}

/// The parent an end device was observed under in the map.
#[derive(Clone, Copy, PartialEq)]
enum Parent {
    Unobserved,
    /// Listed as a child by exactly one reporting node: a known device, or `None` for the
    /// coordinator or a node outside the caller's devices.
    One(Option<usize>),
    /// Listed as a child by more than one node, as stale tables can show.
    Several,
}

/// Rules that read the saved map: routers carrying several end devices, too few routers
/// for the battery devices and devices the map did not see. Neighbors outside `devices`
/// (the coordinator, removed or hidden devices) are never named or counted.
fn map_rules(devices: &[Device], map: &topology::Data, findings: &mut Vec<Value>) {
    let index = devices
        .iter()
        .enumerate()
        .filter_map(|(i, d)| Some((d.ieee?, i)))
        .collect::<HashMap<_, _>>();
    let mut seen = vec![false; devices.len()];
    let mut is_router = vec![false; devices.len()];
    let mut parent = vec![Parent::Unobserved; devices.len()];
    for page in &map.pages {
        let source = index.get(page.source_ieee.as_str()).copied();
        // A node that answered a neighbor-table request is a router.
        if let Some(source) = source.filter(|_| page.error.is_none()) {
            seen[source] = true;
            is_router[source] = true;
        }
        for neighbor in &page.neighbors {
            let Some(&device) = index.get(neighbor.ieee.as_str()) else {
                continue;
            };
            seen[device] = true;
            is_router[device] |= neighbor.device_type == ROUTER;
            if neighbor.device_type == END_DEVICE && neighbor.relationship == CHILD {
                parent[device] = match parent[device] {
                    Parent::Unobserved => Parent::One(source),
                    same if same == Parent::One(source) => same,
                    _ => Parent::Several,
                };
            }
        }
    }

    let mut children = HashMap::<usize, Vec<usize>>::new();
    for (child, observed) in parent.into_iter().enumerate() {
        if let Parent::One(Some(router)) = observed
            && router != child
        {
            children.entry(router).or_default().push(child);
        }
    }
    let by_index = |a: &usize, b: &usize| by_name(&devices[*a], &devices[*b]);
    let most = |a: &(usize, Vec<usize>), b: &(usize, Vec<usize>)| {
        let more = b.1.len().cmp(&a.1.len());
        more.then_with(|| by_name(&devices[a.0], &devices[b.0]))
    };
    let parents = children
        .into_iter()
        .filter(|(_, children)| children.len() >= SINGLE_PARENT_CHILDREN)
        .collect::<Vec<_>>();
    for (router, children) in first(parents, MAX_PARENTS, most) {
        let params = json!({"router":reference(&devices[router]),"count":children.len()});
        let resources = first(children, MAX_LISTED, by_index)
            .into_iter()
            .map(|i| reference(&devices[i]))
            .collect();
        findings.push(finding("single_parent", TIP, params, resources));
    }

    let routers = is_router.iter().filter(|r| **r).count();
    let battery = devices.iter().filter(|d| d.battery).count();
    if battery >= FEW_ROUTERS_BATTERY && battery > BATTERY_PER_ROUTER * routers {
        let params = json!({"routers":routers,"battery_devices":battery});
        findings.push(finding("few_routers", TIP, params, vec![]));
    }

    let missing = devices
        .iter()
        .zip(&seen)
        .filter(|(d, seen)| d.ieee.is_some() && !**seen)
        .map(|(d, _)| d)
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        let params = json!({"count":missing.len()});
        let resources = first(missing, MAX_LISTED, named)
            .into_iter()
            .map(reference)
            .collect();
        findings.push(finding("not_in_map", TIP, params, resources));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::topology::{Data, Neighbor, Page};

    const COORDINATOR: &str = "0x00124b0000000000";
    fn ieee(n: usize) -> String {
        format!("0x{:016x}", 0x00124b0000000000u64 + n as u64)
    }
    fn id(n: usize) -> Uuid {
        Uuid::from_u128(n as u128)
    }
    /// Names and addresses that the test devices borrow.
    struct Fixture {
        names: Vec<String>,
        ieees: Vec<String>,
    }
    impl Fixture {
        fn new(count: usize) -> Self {
            Self {
                names: (1..=count).map(|n| format!("Device {n:04}")).collect(),
                ieees: (1..=count).map(ieee).collect(),
            }
        }
        /// Online mains devices, unheard, never offline; device n has `id(n)` and `ieee(n)`.
        fn devices(&self) -> Vec<Device<'_>> {
            let mut devices = vec![];
            for (i, (name, ieee)) in self.names.iter().zip(&self.ieees).enumerate() {
                devices.push(Device {
                    id: id(i + 1),
                    name: name.as_str(),
                    ieee: Some(ieee.as_str()),
                    availability: "online",
                    battery: false,
                    link: None,
                    offline_count: 0,
                });
            }
            devices
        }
    }
    fn now() -> DateTime<Utc> {
        "2026-10-06T12:00:00Z".parse().unwrap()
    }
    fn neighbor(ieee: String, device_type: u8, relationship: u8) -> Neighbor {
        Neighbor {
            ieee,
            address: 1,
            device_type,
            relationship,
            depth: 1,
            lqi: 200,
        }
    }
    /// End-device children numbered as in `ieee`.
    fn carried(numbers: impl IntoIterator<Item = usize>) -> Vec<Neighbor> {
        let child = |n| neighbor(ieee(n), END_DEVICE, CHILD);
        numbers.into_iter().map(child).collect()
    }
    fn page(source: String, neighbors: Vec<Neighbor>) -> Page {
        Page {
            source_ieee: source,
            source_address: 0,
            observed_at: "2026-10-06T11:59:00Z".into(),
            start_index: 0,
            total: neighbors.len() as u8,
            neighbors,
            error: None,
        }
    }
    fn map(completed_at: &str, pages: Vec<Page>) -> Data {
        Data {
            operation_id: Uuid::nil(),
            epoch: Uuid::nil(),
            started_at: "2026-10-06T11:58:00Z".into(),
            completed_at: completed_at.into(),
            truncated: false,
            pages,
        }
    }
    const RECENT: &str = "2026-10-06T11:59:30Z";
    fn input<'a>(devices: Vec<Device<'a>>, map: Option<&'a Data>) -> Input<'a> {
        Input {
            network: Uuid::nil(),
            network_state: "ready",
            whole_network: true,
            devices,
            map,
            now: now(),
        }
    }
    fn codes(checkup: &Value) -> Vec<&str> {
        let findings = checkup["findings"].as_array().unwrap();
        let codes = findings.iter().map(|f| f["code"].as_str().unwrap());
        codes.collect()
    }
    fn found<'a>(checkup: &'a Value, code: &str) -> Vec<&'a Value> {
        let findings = checkup["findings"].as_array().unwrap();
        findings.iter().filter(|f| f["code"] == code).collect()
    }
    fn ids(finding: &Value) -> Vec<Uuid> {
        let resources = finding["resources"].as_array().unwrap();
        let ids = resources.iter().map(|r| r["id"].as_str().unwrap().parse());
        ids.collect::<Result<_, _>>().unwrap()
    }
    /// The coordinator lists router 1, which lists devices 2 to 1 + `children` as its
    /// end-device children.
    fn star(children: usize) -> Data {
        let router = vec![neighbor(ieee(1), ROUTER, CHILD)];
        let table = carried(2..2 + children);
        let pages = vec![page(COORDINATOR.into(), router), page(ieee(1), table)];
        map(RECENT, pages)
    }

    #[test]
    fn a_healthy_network_without_a_map_is_all_good_with_a_scan_tip() {
        let fixture = Fixture::new(3);
        let checkup = check(&input(fixture.devices(), None));
        assert_eq!(codes(&checkup), ["all_good", "stale_or_missing_map"]);
        assert_eq!(checkup["findings"][0]["severity"], "good");
        assert_eq!(checkup["findings"][0]["params"]["devices"], 3);
        assert_eq!(checkup["findings"][1]["severity"], "tip");
        assert_eq!(checkup["findings"][1]["params"], json!({"map":"missing"}));
        assert_eq!(checkup["attention"], 0);
        assert_eq!(checkup["tips"], 1);
        assert_eq!(checkup["scope"], "network");
        assert_eq!(checkup["map_age_seconds"], Value::Null);
        assert_eq!(checkup["map_completed_at"], Value::Null);
        assert_eq!(checkup["checked_at"], "2026-10-06T12:00:00.000Z");
        assert_eq!(checkup["truncated"], false);
        // A fresh map that sees every device leaves only the all-good finding.
        let routers = (1..=3).map(|n| neighbor(ieee(n), ROUTER, CHILD)).collect();
        let observed = map(RECENT, vec![page(COORDINATOR.into(), routers)]);
        let checkup = check(&input(fixture.devices(), Some(&observed)));
        assert_eq!(codes(&checkup), ["all_good"]);
        assert_eq!(checkup["map_age_seconds"], 30);
        assert_eq!(checkup["map_completed_at"], RECENT);
    }

    #[test]
    fn offline_devices_are_split_by_power_and_listed_by_name_within_the_bound() {
        let fixture = Fixture::new(20);
        let mut devices = fixture.devices();
        for device in devices.iter_mut().take(15) {
            device.availability = "offline";
        }
        for device in devices.iter_mut().skip(18) {
            device.availability = "offline";
            device.battery = true;
        }
        // A stopped network makes devices unavailable, which is not "offline".
        devices[16].availability = "unavailable";
        let checkup = check(&input(devices, None));
        let expected = ["offline_now", "offline_now", "stale_or_missing_map"];
        assert_eq!(codes(&checkup), expected);
        let mains = &checkup["findings"][0];
        assert_eq!(mains["severity"], "attention");
        assert_eq!(mains["params"], json!({"power":"mains","count":15}));
        assert_eq!(ids(mains), (1..=10).map(id).collect::<Vec<_>>());
        assert_eq!(mains["resources"][0]["name"], "Device 0001");
        let battery = &checkup["findings"][1];
        assert_eq!(battery["params"], json!({"power":"battery","count":2}));
        assert_eq!(ids(battery), [id(19), id(20)]);
        assert_eq!(checkup["attention"], 2);
        assert_eq!(checkup["tips"], 1);
    }

    #[test]
    fn devices_that_went_offline_three_times_are_unstable_most_often_first() {
        let fixture = Fixture::new(4);
        let mut devices = fixture.devices();
        for (device, count) in devices.iter_mut().zip([2, 3, 5, u16::MAX]) {
            device.offline_count = count;
        }
        let checkup = check(&input(devices, None));
        let unstable = found(&checkup, "unstable_device");
        assert_eq!(unstable.len(), 1);
        assert_eq!(unstable[0]["severity"], "attention");
        assert_eq!(unstable[0]["params"]["count"], 3);
        assert_eq!(ids(unstable[0]), [id(4), id(3), id(2)]);
        assert_eq!(unstable[0]["resources"][1]["offline_count"], 5);
        assert!(!codes(&checkup).contains(&"all_good"));
    }

    #[test]
    fn weak_signals_follow_the_shared_rating_weakest_first() {
        let fixture = Fixture::new(6);
        let mut devices = fixture.devices();
        let link = |lqi, rssi| Some(Link { lqi, rssi });
        let links = [
            link(Some(10), None),
            link(Some(80), Some(-95)),
            link(Some(9), Some(-90)),
            link(None, Some(-81)),
            link(None, None),
            None,
        ];
        for (device, link) in devices.iter_mut().zip(links) {
            device.link = link;
        }
        let checkup = check(&input(devices, None));
        let weak = found(&checkup, "weak_signal");
        assert_eq!(weak.len(), 1);
        assert_eq!(weak[0]["params"]["count"], 2);
        // Without an LQI the RSSI rates the link; fair (LQI 10 to 98, even with a low RSSI)
        // and unknown links are not weak.
        assert_eq!(ids(weak[0]), [id(4), id(3)]);
        assert_eq!(weak[0]["resources"][0]["lqi"], Value::Null);
        assert_eq!(weak[0]["resources"][1]["lqi"], 9);
        assert_eq!(weak[0]["resources"][1]["rssi"], -90);
    }

    #[test]
    fn a_router_carrying_three_end_devices_alone_is_named() {
        let fixture = Fixture::new(8);
        // Router 1 carries devices 2 to 4 alone and router 5 carries 6 and 7. Both list
        // device 8, so it has no single observed parent.
        let mut observed = star(3);
        observed.pages.push(page(ieee(5), carried(6..=8)));
        let table = &mut observed.pages[1].neighbors;
        table.push(neighbor(ieee(8), END_DEVICE, CHILD));
        // A repeated entry for the same parent is not a second parent.
        table.push(neighbor(ieee(2), END_DEVICE, CHILD));
        let checkup = check(&input(fixture.devices(), Some(&observed)));
        let parents = found(&checkup, "single_parent");
        assert_eq!(parents.len(), 1, "{checkup}");
        assert_eq!(parents[0]["severity"], "tip");
        let router = json!({"id":id(1),"name":"Device 0001"});
        assert_eq!(parents[0]["params"], json!({"router":router,"count":3}));
        assert_eq!(ids(parents[0]), [id(2), id(3), id(4)]);
        // End devices that the coordinator carries are not advice about a router.
        let direct = map(RECENT, vec![page(COORDINATOR.into(), carried(1..=8))]);
        let checkup = check(&input(fixture.devices(), Some(&direct)));
        assert!(found(&checkup, "single_parent").is_empty(), "{checkup}");
    }

    #[test]
    fn single_parent_names_at_most_five_routers_largest_first() {
        // Seven routers; router r carries 3 + r end devices.
        let mut pages = vec![];
        let mut next = 8;
        for router in 1..=7 {
            pages.push(page(ieee(router), carried(next..next + 3 + router)));
            next += 3 + router;
        }
        let fixture = Fixture::new(next - 1);
        let observed = map(RECENT, pages);
        let checkup = check(&input(fixture.devices(), Some(&observed)));
        let parents = found(&checkup, "single_parent");
        assert_eq!(parents.len(), MAX_PARENTS);
        let routers = parents
            .iter()
            .map(|p| p["params"]["router"]["id"].as_str().unwrap().parse())
            .collect::<Result<Vec<Uuid>, _>>()
            .unwrap();
        assert_eq!(routers, [id(7), id(6), id(5), id(4), id(3)]);
        assert_eq!(parents[0]["params"]["count"], 10);
        let listed = parents[0]["resources"].as_array().unwrap();
        assert_eq!(listed.len(), MAX_LISTED);
    }

    #[test]
    fn few_routers_compares_battery_devices_with_map_observed_routers() {
        let advice = |battery: usize, routers: usize| {
            let fixture = Fixture::new(battery + routers);
            let mut devices = fixture.devices();
            for device in devices.iter_mut().skip(routers) {
                device.battery = true;
            }
            let kind = |n: usize| if n <= routers { ROUTER } else { END_DEVICE };
            let table = (1..=battery + routers)
                .map(|n| neighbor(ieee(n), kind(n), CHILD))
                .collect();
            let observed = map(RECENT, vec![page(COORDINATOR.into(), table)]);
            let checkup = check(&input(devices, Some(&observed)));
            let few = found(&checkup, "few_routers");
            let few = few.first()?;
            Some((few["severity"].clone(), few["params"].clone()))
        };
        let alone = json!({"routers":0,"battery_devices":3});
        assert_eq!(advice(3, 0), Some((json!("tip"), alone)));
        assert_eq!(advice(2, 0), None);
        let one = json!({"routers":1,"battery_devices":9});
        assert_eq!(advice(9, 1), Some((json!("tip"), one)));
        assert_eq!(advice(8, 1), None);
        assert_eq!(advice(16, 2), None);
        assert_eq!(advice(17, 2).unwrap().1["routers"], 2);
    }

    #[test]
    fn devices_the_map_did_not_see_are_listed() {
        let fixture = Fixture::new(14);
        let observed = star(3);
        let checkup = check(&input(fixture.devices(), Some(&observed)));
        let missing = found(&checkup, "not_in_map");
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0]["severity"], "tip");
        assert_eq!(missing[0]["params"]["count"], 10);
        assert_eq!(ids(missing[0]), (5..=14).map(id).collect::<Vec<_>>());
        // An unreachable router's own page does not count as seeing it.
        let mut observed = star(0);
        observed.pages[0].neighbors.clear();
        observed.pages[1].error = Some("unreachable".into());
        let fixture = Fixture::new(1);
        let checkup = check(&input(fixture.devices(), Some(&observed)));
        assert_eq!(ids(found(&checkup, "not_in_map")[0]), [id(1)]);
    }

    #[test]
    fn maps_older_than_seven_days_get_a_scan_tip() {
        let fixture = Fixture::new(1);
        let tip = |completed_at: &str| {
            let table = vec![neighbor(ieee(1), ROUTER, CHILD)];
            let observed = map(completed_at, vec![page(COORDINATOR.into(), table)]);
            let checkup = check(&input(fixture.devices(), Some(&observed)));
            let stale = found(&checkup, "stale_or_missing_map");
            let params = stale.first().map(|f| f["params"].clone());
            (checkup["map_age_seconds"].clone(), params)
        };
        let week = json!(MAP_OLD_SECONDS);
        assert_eq!(tip("2026-09-29T12:00:00Z"), (week, None));
        let older = MAP_OLD_SECONDS + 1;
        let params = json!({"map":"old","age_seconds":older});
        assert_eq!(tip("2026-09-29T11:59:59Z"), (json!(older), Some(params)));
        let unreadable = json!({"map":"old","age_seconds":null});
        assert_eq!(tip("not a time"), (Value::Null, Some(unreadable)));
    }

    #[test]
    fn a_stopped_network_needs_attention() {
        let fixture = Fixture::new(2);
        let mut stopped = input(fixture.devices(), None);
        stopped.network_state = "stopped";
        let checkup = check(&stopped);
        let expected = ["network_not_running", "stale_or_missing_map"];
        assert_eq!(codes(&checkup), expected);
        assert_eq!(checkup["findings"][0]["params"]["state"], "stopped");
        assert_eq!(checkup["attention"], 1);
    }

    #[test]
    fn hidden_devices_are_never_named_or_counted() {
        // The map shows router 1 with three end devices, but the caller sees only devices
        // 1 to 3; device 4 is hidden and appears only as an address in the map.
        let fixture = Fixture::new(4);
        let mut devices = fixture.devices();
        devices.pop();
        let observed = star(3);
        let checkup = check(&input(devices, Some(&observed)));
        assert!(found(&checkup, "single_parent").is_empty(), "{checkup}");
        assert!(found(&checkup, "not_in_map").is_empty(), "{checkup}");
        let text = checkup.to_string();
        assert!(!text.contains(&id(4).to_string()), "{text}");
        assert!(!text.contains(&ieee(4)), "{text}");
        assert_eq!(checkup["devices"], 3);

        // A resource-scoped caller gets advice about its own devices only and no map
        // advice, even when a map exists.
        let mut devices = fixture.devices();
        devices.retain(|d| d.id == id(2));
        devices[0].availability = "offline";
        let mut scoped = input(devices, Some(&observed));
        scoped.whole_network = false;
        let checkup = check(&scoped);
        assert_eq!(codes(&checkup), ["offline_now"]);
        assert_eq!(ids(&checkup["findings"][0]), [id(2)]);
        assert_eq!(checkup["scope"], "devices");
        assert_eq!(checkup["map_age_seconds"], Value::Null);
        assert_eq!(checkup["map_completed_at"], Value::Null);
        assert_eq!(checkup["devices"], 1);
    }

    #[test]
    fn every_finding_stays_within_its_bounds_for_a_full_network() {
        let fixture = Fixture::new(1000);
        let mut devices = fixture.devices();
        for (n, device) in devices.iter_mut().enumerate() {
            device.availability = "offline";
            device.battery = n % 2 == 1;
            device.offline_count = 9;
            device.link = Some(Link {
                // A last hop is weak below LQI 10.
                lqi: Some(9),
                rssi: None,
            });
        }
        // Forty routers, each carrying ten end devices.
        let mut pages = vec![];
        for router in 0..40 {
            let head = router * 25 + 1;
            pages.push(page(ieee(head), carried(head + 1..head + 11)));
        }
        let observed = map("2026-01-01T00:00:00Z", pages);
        let mut stopped = input(devices, Some(&observed));
        stopped.network_state = "stopped";
        let checkup = check(&stopped);
        let findings = checkup["findings"].as_array().unwrap();
        assert!(findings.len() <= MAX_FINDINGS);
        let mut expected = vec!["network_not_running", "offline_now", "offline_now"];
        expected.extend(["unstable_device", "weak_signal"]);
        expected.extend(["single_parent"; MAX_PARENTS]);
        expected.extend(["few_routers", "not_in_map", "stale_or_missing_map"]);
        assert_eq!(codes(&checkup), expected);
        for finding in findings {
            let listed = finding["resources"].as_array().unwrap();
            assert!(listed.len() <= MAX_LISTED, "{finding}");
        }
        assert_eq!(found(&checkup, "not_in_map")[0]["params"]["count"], 560);
        assert_eq!(checkup["attention"], 5);
        assert_eq!(checkup["tips"], 8);
        assert_eq!(checkup["truncated"], false);
    }
}
