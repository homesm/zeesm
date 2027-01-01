use super::*;
use std::net::{Ipv4Addr, UdpSocket};

fn name(out: &mut Vec<u8>, value: &str) {
    for label in value.split('.') {
        out.push(label.len() as u8);
        out.extend_from_slice(label.as_bytes());
    }
    out.push(0);
}
fn record(out: &mut Vec<u8>, owner: &str, kind: u16, data: &[u8]) {
    name(out, owner);
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(&[0, 1, 0, 0, 0, 10]);
    out.extend_from_slice(&(data.len() as u16).to_be_bytes());
    out.extend_from_slice(data);
}
/// One announced coordinator: service type, instance, port, address and TXT entries.
type Announcement = (&'static str, &'static str, u16, [u8; 4], Vec<&'static str>);
fn answer(id: [u8; 2], announcements: &[Announcement]) -> Vec<u8> {
    let mut out = vec![id[0], id[1], 0x84, 0, 0, 0];
    out.extend_from_slice(&((announcements.len() * 4) as u16).to_be_bytes());
    out.extend_from_slice(&[0, 0, 0, 0]);
    for (service, instance, port, address, txt) in announcements {
        let full = format!("{instance}.{service}");
        let host = format!("{}.local", instance.to_ascii_lowercase());
        let mut data = vec![];
        name(&mut data, &full);
        record(&mut out, service, 12, &data);
        let mut data = vec![0, 0, 0, 0];
        data.extend_from_slice(&port.to_be_bytes());
        name(&mut data, &host);
        record(&mut out, &full, 33, &data);
        let data: Vec<u8> = txt
            .iter()
            .flat_map(|e| std::iter::once(e.len() as u8).chain(e.bytes()))
            .collect();
        record(&mut out, &full, 16, &data);
        record(&mut out, &host, 1, address);
    }
    out
}

/// Answers multicast DNS queries by legacy unicast, as coordinator firmware does, until the
/// returned flag is cleared.
fn responder(announcements: Vec<Announcement>) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 5353)).expect("bind the mDNS port");
    socket
        .join_multicast_v4(&Ipv4Addr::new(224, 0, 0, 251), &Ipv4Addr::UNSPECIFIED)
        .unwrap();
    socket
        .set_read_timeout(Some(Wait::from_millis(100)))
        .unwrap();
    let running = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let flag = running.clone();
    std::thread::spawn(move || {
        let mut buffer = [0u8; 1500];
        while flag.load(std::sync::atomic::Ordering::Relaxed) {
            let Ok((length, from)) = socket.recv_from(&mut buffer) else {
                continue;
            };
            // Queries only: responses (QR set) are ignored.
            if length < 12 || buffer[2] & 0x80 != 0 || from.port() == 5353 {
                continue;
            }
            let _ = socket.send_to(&answer([buffer[0], buffer[1]], &announcements), from);
        }
    });
    running
}

/// A SMLIGHT information page on port 80, with the adapter's MAC address when `mac` names one.
async fn information_page(mac: Option<&'static str>) -> tokio::task::JoinHandle<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:80")
        .await
        .expect("bind port 80");
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request).await;
            // As SLZB-OS v3.4.2 reports it: Zigbee router firmware on the first radio, an
            // OpenThread RCP on the second, and the Z-Wave chip as type 0.
            let body = r#"{"Info":{"model":"SLZB-Ultima3","hostname":"SLZB-Ultima3","radios":[{"chip_index":0,"zb_hw":"EFR32MG24","zb_type":1,"zb_version":20240716},{"chip_index":1,"zb_hw":"CC2674P10","zb_type":2,"zb_version":20260304},{"chip_index":2,"zb_hw":"EFR32ZG23","zb_type":0,"zb_version":0}]}}"#
                .replacen(
                    r#""radios""#,
                    &mac.map_or(r#""radios""#.to_owned(), |mac| {
                        format!(r#""MAC":"{mac}","radios""#)
                    }),
                    1,
                );
            let response = if request.starts_with(b"GET /ha_info ") {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            } else {
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_owned()
            };
            let _ = stream.write_all(response.as_bytes()).await;
        }
    })
}

async fn discover(w: &World, token: &str, body: Value) -> reqwest::Response {
    w.client
        .post(format!(
            "{}/api/v1/configuration/coordinators/discover",
            w.url
        ))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap()
}

async fn read(w: &World, token: &str, body: Value) -> reqwest::Response {
    w.client
        .post(format!("{}/api/v1/configuration/coordinators/read", w.url))
        .bearer_auth(token)
        .json(&body)
        .send()
        .await
        .unwrap()
}

/// Fake USB serial ports in the container's /dev: a by-id link and a bare port.
struct UsbPorts;
impl UsbPorts {
    fn create() -> Self {
        std::fs::create_dir_all("/dev/serial/by-id")
            .expect("tests run as root in the test container");
        std::fs::write("/dev/ttyUSB7", b"").unwrap();
        std::fs::write("/dev/ttyACM7", b"").unwrap();
        let _ = std::fs::remove_file(
            "/dev/serial/by-id/usb-SMLIGHT_SMLIGHT_SLZB-07Mg24_e2e-if00-port0",
        );
        std::os::unix::fs::symlink(
            "../../ttyUSB7",
            "/dev/serial/by-id/usb-SMLIGHT_SMLIGHT_SLZB-07Mg24_e2e-if00-port0",
        )
        .unwrap();
        Self
    }
}
impl Drop for UsbPorts {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(
            "/dev/serial/by-id/usb-SMLIGHT_SMLIGHT_SLZB-07Mg24_e2e-if00-port0",
        );
        let _ = std::fs::remove_file("/dev/ttyUSB7");
        let _ = std::fs::remove_file("/dev/ttyACM7");
    }
}

#[tokio::test]
async fn coordinator_search_offers_announced_usb_and_addressed_coordinators_but_not_configured_ones()
 {
    let mut w = World::start(false).await;
    let configured =
        w.get("/api/v1/configuration").await["configuration"]["networks"][0]["transport"]
            .as_str()
            .unwrap()
            .to_owned();
    let configured_port: u16 = configured.rsplit(':').next().unwrap().parse().unwrap();
    let page = information_page(None).await;
    let _usb = UsbPorts::create();
    let running = responder(vec![
        (
            "_slzb-06._tcp.local",
            "SLZB-Ultima3",
            6638,
            [127, 0, 0, 1],
            vec![],
        ),
        (
            "_zigbee-coordinator._tcp.local",
            "Attic hub",
            6640,
            [127, 0, 0, 3],
            vec!["radio_type=ezsp", "serial_number=attic-1"],
        ),
        // The emulator radio the daemon already uses.
        (
            "_zigbee-coordinator._tcp.local",
            "Living room",
            configured_port,
            [127, 0, 0, 1],
            vec!["radio_type=znp", "serial_number=lr-1"],
        ),
        (
            "_printer._tcp.local",
            "Office printer",
            631,
            [127, 0, 0, 4],
            vec![],
        ),
    ]);
    let started = std::time::Instant::now();
    let response = discover(&w, &w.token, json!({})).await;
    let elapsed = started.elapsed();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["cache-control"], "no-store");
    let report: Value = response.json().await.unwrap();
    assert!(elapsed < Wait::from_secs(5), "search took {elapsed:?}");
    assert_eq!(report["network"], "searched", "{report}");
    assert_eq!(report["usb"], "searched", "{report}");
    assert_eq!(report["already_added"], 1, "{report}");
    let found = report["coordinators"].as_array().unwrap();
    let by = |key: &str, value: &str| {
        found
            .iter()
            .find(|f| f[key] == value)
            .unwrap_or_else(|| panic!("{value} in {report}"))
    };
    let ultima = by("model", "SLZB-Ultima3");
    assert_eq!(ultima["connection"], "network");
    assert_eq!(ultima["host"], "127.0.0.1");
    assert_eq!(ultima["port"], 6638);
    assert_eq!(ultima["vendor"], "SMLIGHT");
    assert_eq!(ultima["chips"], json!(["EFR32MG24", "CC2674P10"]));
    // Router firmware forms no network; a Thread RCP needs ZigbeeHostStack, which is off here.
    assert_eq!(
        ultima["radios"],
        json!([{"chip":"EFR32MG24","firmware":"router"},{"chip":"CC2674P10","firmware":"thread_rcp"}]),
        "{ultima}"
    );
    // The report, with each radio's firmware, matches the published schema.
    let contract = super::api_contract_tests::Contract::load(&w).await;
    contract.named("CoordinatorDiscovery", &report);
    let attic = by("name", "Attic hub");
    assert_eq!(attic["backend"], "ember");
    assert_eq!(attic["host"], "127.0.0.3");
    assert_eq!(attic["port"], 6640);
    assert_eq!(attic["serial_number"], "attic-1");
    let stick = by(
        "path",
        "/dev/serial/by-id/usb-SMLIGHT_SMLIGHT_SLZB-07Mg24_e2e-if00-port0",
    );
    assert_eq!(stick["connection"], "serial");
    assert_eq!(stick["model"], "SMLIGHT SLZB-07Mg24");
    assert_eq!(stick["backend"], "ember");
    let bare = by("path", "/dev/ttyACM7");
    assert!(bare.get("backend").is_none(), "{bare}");
    assert!(
        !found
            .iter()
            .any(|f| f["name"] == "Living room" || f["name"] == "Office printer"),
        "{report}"
    );
    // Found coordinators name the preset of their model; a USB device without one or a driver
    // suggestion is of unknown kind.
    assert_eq!(ultima["preset"], "smlight-slzb-ultima3");
    assert_eq!(stick["preset"], "smlight-slzb-07mg24");
    assert_eq!(bare["unknown_kind"], true);
    assert!(stick.get("unknown_kind").is_none(), "{stick}");
    running.store(false, std::sync::atomic::Ordering::Relaxed);

    // Reading their firmware streams each coordinator's readings as they change: every radio of
    // the Ultima3's preset at its port and the Attic hub, none answering here; the stick, which
    // is no serial device, ends its sweep at its first step; the device of unknown kind is not
    // read.
    let keys: Vec<String> = found
        .iter()
        .map(|f| match f["path"].as_str() {
            Some(path) => path.to_owned(),
            None => format!("{}:{}", f["host"].as_str().unwrap(), f["port"]),
        })
        .collect();
    let lines = read(&w, &w.token, json!({"coordinators":keys})).await;
    assert_eq!(lines.status(), 200);
    assert_eq!(lines.headers()["content-type"], "application/x-ndjson");
    let body = lines.text().await.unwrap();
    let mut last = std::collections::BTreeMap::new();
    for line in body.lines() {
        let update: Value = serde_json::from_str(line).unwrap();
        contract.named("RadioReadingUpdate", &update);
        last.insert(update["key"].as_str().unwrap().to_owned(), update);
    }
    let ultima_read = &last["127.0.0.1:6638"]["readings"];
    assert_eq!(
        ultima_read
            .as_array()
            .unwrap()
            .iter()
            .map(|r| (
                r["label"].clone(),
                r["transport"].clone(),
                r["finding"].clone()
            ))
            .collect::<Vec<_>>(),
        [
            (
                json!("CC2674P10"),
                json!("tcp:127.0.0.1:7638"),
                json!("unreachable")
            ),
            (
                json!("EFR32MG24"),
                json!("tcp:127.0.0.1:6638"),
                json!("unreachable")
            )
        ],
        "{body}"
    );
    assert_eq!(
        last["127.0.0.3:6640"]["readings"][0]["finding"],
        "unreachable"
    );
    let stick_read =
        &last["/dev/serial/by-id/usb-SMLIGHT_SMLIGHT_SLZB-07Mg24_e2e-if00-port0"]["readings"][0];
    assert_eq!(stick_read["state"], "read", "{body}");
    assert_eq!(stick_read["finding"], "unreachable", "{body}");
    assert_eq!(stick_read["asked"], "ember", "{body}");
    assert_eq!(
        stick_read["serial"],
        json!({"baud":115200,"flow_control":"software"})
    );
    assert_eq!(last["/dev/ttyACM7"]["unknown_kind"], true);
    assert_eq!(last["/dev/ttyACM7"]["readings"], json!([]));
    // A coordinator the last search did not find is not read.
    let missing = read(&w, &w.token, json!({"coordinators":["192.0.2.1:6638"]})).await;
    assert_eq!(missing.status(), 404);

    // A coordinator named by address, such as one reached over a VPN.
    let report: Value = discover(&w, &w.token, json!({"address":"127.0.0.1"}))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(report["network"], "skipped");
    assert_eq!(report["address"], "127.0.0.1");
    assert_eq!(report["coordinators"][0]["source"], "address");
    assert_eq!(report["coordinators"][0]["model"], "SLZB-Ultima3");
    // With ZigbeeHostStack on, the Thread RCP radio is offered its driver.
    #[cfg(feature = "radio-zhs")]
    {
        let mut config = std::fs::read_to_string(&w.config).unwrap();
        config.push_str("\n[host_stack]\nenabled=true\n");
        std::fs::write(&w.config, config).unwrap();
        w.restart().await;
        let report: Value = discover(&w, &w.token, json!({"address":"127.0.0.1"}))
            .await
            .json()
            .await
            .unwrap();
        assert_eq!(
            report["coordinators"][0]["radios"],
            json!([{"chip":"EFR32MG24","firmware":"router"},{"chip":"CC2674P10","firmware":"thread_rcp","backend":"zhs"}]),
            "{report}"
        );
        contract.named("CoordinatorDiscovery", &report);
    }
    // A coordinator recorded with its MAC address is recognized wherever its adapter is found,
    // here while its recorded address no longer answers; the report names it.
    page.abort();
    let _ = page.await;
    let _page = information_page(Some("58:E6:C5:12:34:56")).await;
    let mut config = std::fs::read_to_string(&w.config).unwrap();
    config.push_str(
        r#"
[[coordinators]]
id="1f6c3a52-0d2e-4b7a-9c41-5e8f2a7d0b63"
name="Ultima at home"
mac="58:e6:c5:12:34:56"
backend="znp"
transport="tcp:192.0.2.10:7638"
"#,
    );
    std::fs::write(&w.config, config).unwrap();
    w.restart().await;
    let report: Value = discover(&w, &w.token, json!({"address":"127.0.0.1"}))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(report["coordinators"], json!([]), "{report}");
    assert_eq!(report["already_added"], 1, "{report}");
    assert_eq!(
        report["added"][0]["coordinator_name"], "Ultima at home",
        "{report}"
    );
    assert_eq!(
        report["added"][0]["coordinator_id"],
        "1f6c3a52-0d2e-4b7a-9c41-5e8f2a7d0b63"
    );
    assert_eq!(report["added"][0]["mac"], "58:e6:c5:12:34:56");
    contract.named("CoordinatorDiscovery", &report);
    // The same adapter announced by multicast DNS carries the MAC address from its page too, so
    // it is never offered (and read) as a new coordinator.
    let announcing = responder(vec![(
        "_slzb-06._tcp.local",
        "SLZB-Ultima3",
        6638,
        [127, 0, 0, 1],
        vec![],
    )]);
    let report: Value = discover(&w, &w.token, json!({}))
        .await
        .json()
        .await
        .unwrap();
    announcing.store(false, std::sync::atomic::Ordering::Relaxed);
    let ultima = report["added"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["source"] == "network")
        .unwrap_or_else(|| panic!("the announced adapter is not recognized: {report}"));
    assert_eq!(ultima["coordinator_name"], "Ultima at home", "{report}");
    assert_eq!(ultima["mac"], "58:e6:c5:12:34:56");
    assert!(
        !report["coordinators"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["model"] == "SLZB-Ultima3"),
        "{report}"
    );
    contract.named("CoordinatorDiscovery", &report);
    contract.finish();
    let report: Value = discover(&w, &w.token, json!({"address":"127.0.0.1:9"}))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(report["coordinators"], json!([]));
    let invalid = discover(&w, &w.token, json!({"address":"http://127.0.0.1/x"})).await;
    assert_eq!(invalid.status(), 422);
    let unknown = discover(&w, &w.token, json!({"addresses":[]})).await;
    assert_eq!(unknown.status(), 422);

    // Searching and identifying a radio need configuration authority.
    let reader = w.grant("reader", &["read"], &[]).await;
    assert_eq!(discover(&w, &reader, json!({})).await.status(), 403);
    let identify = w
        .client
        .post(format!(
            "{}/api/v1/configuration/coordinators/identify",
            w.url
        ))
        .bearer_auth(&reader)
        .json(&json!({"transport":"tcp:127.0.0.1:9"}))
        .send()
        .await
        .unwrap();
    assert_eq!(identify.status(), 403);
    assert_eq!(
        read(&w, &reader, json!({"coordinators":[]})).await.status(),
        403
    );
}
