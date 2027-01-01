//! The network set-up's radio search, as the module makes it: what a coordinator search found,
//! less the radios the module's networks use, read quickly by zeesm's own firmware reading
//! (`radio_sweep`), then listed with each radio's verdict; a serial radio that did not answer is
//! asked at every speed when the person asks, and that sweep stops at once when asked to. The
//! radios: a USB stick whose emulated Z-Stack answers only at 460800 baud with RTS/CTS (a
//! pseudo-terminal), an emulated EmberZNet coordinator announced as Z-Stack, a silent network
//! port, a silent serial radio (a pseudo-terminal whose bytes go nowhere), a serial port another
//! program holds, and the radio a network of the module runs on.
#![cfg(all(
    feature = "homesm-module",
    feature = "radio-znp",
    feature = "radio-ezsp"
))]

#[path = "support/ports.rs"]
mod ports;

use std::process::{Child, Command, Stdio};
use std::time::Duration;
use zeesm::coordinator_discovery::{Added, Found, Report, Scan};
use zeesm::homesm::search::{self, Mark, Row, Search, Used};
use zeesm::radio_sweep::{State, Sweep};

struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// An emulator on a port it chooses and reports.
async fn emulator(binary: &str, args: &[&str]) -> (Process, u16) {
    let mut command = Command::new(binary);
    command
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    let (child, port) = ports::listen(&mut command, "emulator").await;
    (Process(child), port)
}

/// A port where a radio is fitted but answers nothing: it takes every byte and sends none.
async fn silent() -> u16 {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let _ = tokio::io::copy(&mut stream, &mut tokio::io::sink()).await;
            });
        }
    });
    port
}

/// A USB serial radio on a pseudo-terminal (`ui/tests/serial-radio.py`): bytes reach the
/// emulator behind it only at its own speed and flow control.
struct SerialRadio(Child);
impl SerialRadio {
    fn start(tty: &std::path::Path, by_id: &std::path::Path, port: u16) -> Self {
        let mut child = Command::new("python3")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/ui/tests/serial-radio.py"
            ))
            .arg(tty)
            .arg(by_id)
            .arg(port.to_string())
            .args(["460800", "hardware"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("python3 runs the serial radio");
        let mut ready = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(child.stdout.take().unwrap()),
            &mut ready,
        )
        .unwrap();
        assert_eq!(ready.trim(), "ready");
        Self(child)
    }
}
impl Drop for SerialRadio {
    fn drop(&mut self) {
        // The radio removes its paths when its input closes.
        drop(self.0.stdin.take());
        let _ = self.0.wait();
    }
}

fn network(name: &str, port: u16, backend: &'static str) -> Found {
    Found {
        connection: "network",
        source: "network",
        name: name.into(),
        backend: Some(backend),
        host: Some("127.0.0.1".into()),
        port: Some(port),
        ..Found::default()
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_search_reads_each_radio_found_and_lists_its_verdict() {
    let (_znp, znp) = emulator(env!("CARGO_BIN_EXE_zeesm-znp-emulator"), &[]).await;
    let (_ezsp, ezsp) = emulator(env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"), &[]).await;
    let (_used, used_port) = emulator(env!("CARGO_BIN_EXE_zeesm-znp-emulator"), &[]).await;
    let quiet = silent().await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("dev/serial/by-id")).unwrap();
    let by_id = dir
        .path()
        .join("dev/serial/by-id/usb-SMLIGHT_SMLIGHT_SLZB-07p10_search-if00-port0");
    let _stick = SerialRadio::start(&dir.path().join("dev/ttyUSB5"), &by_id, znp);
    // A radio fitted on a serial port that answers nothing, as a board's radio without
    // coordinator firmware.
    let mute = dir
        .path()
        .join("dev/serial/by-id/usb-Silicon_Labs_mute-if00-port0");
    let _mute = SerialRadio::start(&dir.path().join("dev/ttyUSB6"), &mute, quiet);
    // A serial port another program holds open, as a terminal program would.
    let held = dir.path().join("dev/ttyACM5");
    std::fs::write(&held, b"").unwrap();
    let _holder = Process(
        Command::new("sleep")
            .arg("120")
            .stdin(std::fs::File::open(&held).unwrap())
            .spawn()
            .unwrap(),
    );

    let found = vec![
        Found {
            connection: "serial",
            source: "usb",
            name: "SMLIGHT SLZB-07p10".into(),
            vendor: Some("SMLIGHT".into()),
            model: Some("SMLIGHT SLZB-07p10".into()),
            preset: Some("smlight-slzb-07p10"),
            path: Some(by_id.to_string_lossy().into_owned()),
            usb_id: Some("10c4:ea60".into()),
            ..Found::default()
        },
        network("Attic hub", ezsp, "znp"),
        network("Garage hub", quiet, "znp"),
        Found {
            connection: "serial",
            source: "usb",
            name: "Sonoff Zigbee 3.0 USB Dongle Plus".into(),
            backend: Some("znp"),
            path: Some(held.to_string_lossy().into_owned()),
            ..Found::default()
        },
        Found {
            connection: "serial",
            source: "usb",
            name: "Silicon Labs radio".into(),
            backend: Some("ember"),
            path: Some(mute.to_string_lossy().into_owned()),
            ..Found::default()
        },
    ];
    let used = vec![Used {
        transport: format!("tcp:127.0.0.1:{used_port}"),
        radio: format!("Network coordinator 127.0.0.1:{used_port}"),
        network: "the Zigbee network".into(),
        own: false,
        firmware: Some("Z-Stack 3.x.0 build 20250321 (2.7.1)".into()),
        zigbee: Some("Zigbee 3.0".into()),
    }];
    let report = Report {
        coordinators: found,
        // Found again: the network's radio, which is never read.
        added: vec![Added {
            found: network("Living room", used_port, "znp"),
            coordinator_id: uuid::Uuid::from_u128(0),
            coordinator_name: "the Zigbee network".into(),
        }],
        already_added: 1,
        network: Scan::Searched,
        usb: Scan::Searched,
        address: None,
        container: false,
        board: None,
    };
    let plan = search::plan(&report, &used, false, Sweep::Quick);
    assert!(
        plan.iter()
            .all(|c| c.probes.iter().all(|p| p.transport != used[0].transport)),
        "{plan:?}"
    );
    let checks = zeesm::radio_check::Service::open(dir.path());
    let started = std::time::Instant::now();
    let readings =
        zeesm::radio_sweep::read(&checks, plan, &search::transports(&used), None, None).await;
    let elapsed = started.elapsed();
    let mut search = Search {
        report,
        readings,
        used: used.clone(),
        elapsed,
        swept: vec![],
        left_out: vec![],
    };
    let rows = search.rows();
    let row = |rows: &[Row], title: &str| {
        rows.iter()
            .find(|r| r.title == title)
            .unwrap_or_else(|| panic!("{title} is not listed: {rows:#?}"))
            .clone()
    };

    // The network's radio comes first: used, not offered, with the firmware it runs.
    assert_eq!(rows[0].title, used[0].radio);
    assert_eq!(rows[0].found, "Used by the Zigbee network: not offered");
    assert_eq!(rows[0].mark, Mark::Warning);
    assert!(!rows[0].offered);
    assert!(!rows.iter().any(|r| r.title == "Living room"), "{rows:#?}");

    // Read quickly, the stick did not answer: Z-Stack was asked at 115200 baud alone. It is
    // offered to be asked at every speed.
    let stick = row(&rows, "SMLIGHT SLZB-07p10");
    assert_eq!(
        (stick.mark, stick.found.as_str()),
        (
            Mark::Failed,
            "Did not answer when asked Z-Stack at 115200 baud, no flow control; Z-Stack at 115200 baud, hardware flow control"
        ),
        "{stick:#?}"
    );
    let stick_port = format!("serial:{}", by_id.to_string_lossy());
    assert_eq!(stick.sweep.as_deref(), Some(stick_port.as_str()));
    // Asked at every speed, it answered at the seventh step: Z-Stack at every speed without
    // flow control first; its settings take what answered.
    assert!(search::sweep(&checks, &mut search, &stick_port, None, None).await);
    let rows = search.rows();
    let stick = row(&rows, "SMLIGHT SLZB-07p10");
    assert_eq!(stick.sweep, None, "{stick:#?}");
    assert_eq!(stick.mark, Mark::Good, "{stick:#?}");
    assert!(
        stick
            .found
            .ends_with(" at 460800 baud, hardware flow control: Z-Stack"),
        "{stick:#?}"
    );
    assert!(
        stick.firmware.as_deref().unwrap().starts_with("Z-Stack "),
        "{stick:#?}"
    );
    assert_eq!(stick.zigbee.as_deref(), Some("Zigbee 3.0"));
    assert_eq!(
        stick.settings,
        search::Settings {
            backend: Some("znp"),
            baud: 460_800,
            flow: "hardware"
        }
    );
    // Identified: the set-up connects with those settings without asking for them.
    assert!(stick.known, "{stick:#?}");
    // The EmberZNet coordinator announced as Z-Stack: its firmware chooses the protocol.
    let attic = row(&rows, "Attic hub");
    assert_eq!(attic.mark, Mark::Good, "{attic:#?}");
    assert!(
        attic.firmware.as_deref().unwrap().starts_with("EmberZNet "),
        "{attic:#?}"
    );
    assert_eq!(attic.settings.backend, Some("ezsp"));
    // A network coordinator identified by its firmware: its protocol, at its address and port.
    assert!(attic.known, "{attic:#?}");
    // Nothing answers at the silent port.
    let garage = row(&rows, "Garage hub");
    assert_eq!(
        (garage.mark, garage.found.as_str()),
        (Mark::Failed, "No Zigbee coordinator firmware answered"),
        "{garage:#?}"
    );
    assert_eq!(garage.firmware, None);
    assert!(!garage.known, "{garage:#?}");
    // The port another program holds is not opened.
    let dongle = row(&rows, "Sonoff Zigbee 3.0 USB Dongle Plus");
    assert_eq!(dongle.mark, Mark::Warning);
    assert!(!dongle.known, "{dongle:#?}");
    assert_eq!(
        dongle.found,
        "In use by another program (sleep): not opened"
    );
    assert_eq!(rows.iter().filter(|r| r.offered).count(), 5, "{rows:#?}");
    // The silent serial radio did not answer EmberZNet at 115200 baud with either flow control.
    let silent = row(&rows, "Silicon Labs radio");
    assert_eq!(
        (silent.mark, silent.found.as_str()),
        (
            Mark::Failed,
            "Did not answer when asked EmberZNet at 115200 baud, software flow control; EmberZNet at 115200 baud, hardware flow control"
        ),
        "{silent:#?}"
    );
    // A quick reading ends within its bound for each radio, radios read side by side; the
    // silent network port waits out its identification of every driver, the slowest here.
    assert!(
        elapsed < zeesm::radio_sweep::QUICK_LIMIT + Duration::from_secs(5),
        "{elapsed:?}"
    );
    // Asked at every speed, the silent radio's sweep is stopped after its second step: it ends
    // at once, says so, and stays offered to be asked again.
    let silent_port = format!("serial:{}", mute.to_string_lossy());
    let (stopping, stop) = zeesm::radio_sweep::Stop::new();
    let (updates, mut steps) = tokio::sync::mpsc::channel::<zeesm::radio_sweep::Update>(8);
    let watcher = tokio::spawn(async move {
        while let Some(update) = steps.recv().await {
            let at = update.readings.iter().find_map(|r| match &r.state {
                State::Checking {
                    number: Some(number),
                    steps: Some(total),
                    ..
                } => Some((*number, *total)),
                _ => None,
            });
            if let Some((number, total)) = at
                && number == 2
            {
                let _ = stopping.send(true);
                return (std::time::Instant::now(), total);
            }
        }
        panic!("the sweep never reached its second step");
    });
    assert!(
        search::sweep(
            &checks,
            &mut search,
            &silent_port,
            Some(&updates),
            Some(&stop)
        )
        .await
    );
    let ended = std::time::Instant::now();
    let (stopped_at, total) = watcher.await.unwrap();
    assert!(total > 2, "{total} steps");
    assert!(
        ended.duration_since(stopped_at) < Duration::from_secs(2),
        "the sweep took {:?} to stop",
        ended.duration_since(stopped_at)
    );
    let rows = search.rows();
    let silent = row(&rows, "Silicon Labs radio");
    assert_eq!(
        (silent.mark, silent.found.as_str()),
        (Mark::Warning, "Stopped before it answered"),
        "{silent:#?}"
    );
    assert_eq!(silent.sweep.as_deref(), Some(silent_port.as_str()));
    // A stopped radio's port is let go: it can be asked again at once.
    let mut again = search::plan(&search.report, &used, false, Sweep::Quick);
    for coordinator in &mut again {
        coordinator.probes.retain(|p| p.transport == silent_port);
    }
    let reread =
        zeesm::radio_sweep::read(&checks, again, &search::transports(&used), None, None).await;
    assert!(
        reread.iter().flat_map(|u| &u.readings).any(|r| matches!(
            &r.state,
            State::Read { identification, .. } if identification.finding == zeesm::radio_check::Finding::NoAnswer
        )),
        "{reread:#?}"
    );
}
