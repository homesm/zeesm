#![cfg(feature = "radio-deconz")]
#[path = "support/ports.rs"]
mod ports;
use std::{
    process::{Child, Command, Stdio},
    time::Duration,
};
use tokio::{net::TcpStream, time::Instant};
use zeesm::backends::{
    deconz_link::Link,
    deconz_wire::{self, Frame},
};
struct Emulator(Child);
impl Drop for Emulator {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct Task(tokio::task::JoinHandle<()>);
impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}
fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(2)
}
async fn start(args: &[&str]) -> (Emulator, Link) {
    let port = ports::allocate();
    let address = format!("127.0.0.1:{port}");
    let child = Emulator(
        Command::new(env!("CARGO_BIN_EXE_zeesm-deconz-emulator"))
            .args(["--listen", &address])
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    for _ in 0..100 {
        if let Ok(stream) = TcpStream::connect(&address).await {
            stream.set_nodelay(true).unwrap();
            return (child, Link::open(stream));
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("deCONZ emulator did not start");
}
#[tokio::test]
async fn native_slip_checksum_escaping_and_firmware_queue_draining() {
    assert_eq!(
        Frame {
            command: 7,
            sequence: 0,
            status: 0,
            payload: vec![0; 3]
        }
        .encode()
        .unwrap(),
        [0xc0, 7, 0, 0, 8, 0, 0, 0, 0, 0xf1, 0xff, 0xc0]
    );
    let (_emulator, link) = start(&["--fragment", "--queue-fixture"]).await;
    let mut bus = link.subscribe();
    assert_eq!(
        link.parameter(1, &[], deadline()).await.unwrap(),
        0x00124b000000c0dbu64.to_le_bytes()
    );
    let _pump = Task(link.pump());
    let mut confirms = vec![];
    let mut reports = 0;
    tokio::time::timeout(Duration::from_secs(2), async {
        while confirms.len() != 2 || reports != 2 {
            let f = bus.recv().await.unwrap();
            if f.command == 4 {
                confirms.push(f.data().unwrap()[1]);
            }
            if f.command == 0x17 {
                reports += 1;
                assert_eq!(f.data().unwrap()[5], 4);
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(confirms, [7, 8]);
    assert_eq!(*link.state().borrow(), Some(0x22));
    let mut jobs = vec![];
    for _ in 0..16 {
        let link = link.clone();
        jobs.push(tokio::spawn(async move {
            link.parameter(0x22, &[], deadline()).await.unwrap()
        }));
    }
    for job in jobs {
        assert_eq!(job.await.unwrap(), [0x0b, 1]);
    }
    assert!(link.parameter(0xff, &[], deadline()).await.is_err());
    assert!(*link.health().borrow());
}
#[tokio::test]
async fn native_slip_corruption_wrong_command_and_timeout_close_without_retry() {
    for args in [
        &["--corrupt-first-response"][..],
        &["--wrong-command"][..],
        &["--response-delay-ms", "500"][..],
    ] {
        let (_emulator, link) = start(args).await;
        assert!(
            link.parameter(1, &[], Instant::now() + Duration::from_millis(100))
                .await
                .is_err()
        );
        let mut health = link.health();
        if *health.borrow() {
            tokio::time::timeout(Duration::from_millis(500), health.changed())
                .await
                .unwrap()
                .unwrap();
        }
        assert!(!*health.borrow());
    }
}

#[tokio::test]
async fn exhausted_transaction_identifiers_delay_requests_instead_of_closing_the_link() {
    let (_emulator, link) = start(&[]).await;
    let began = Instant::now();
    // 256 answered identifiers stay reserved for 5 s; the next request waits for one.
    for _ in 0..260 {
        let deadline = Instant::now() + Duration::from_secs(10);
        link.parameter(1, &[], deadline).await.unwrap();
    }
    assert!(
        began.elapsed() >= Duration::from_secs(4),
        "identifiers were reused early"
    );
    assert!(*link.health().borrow());
}

/// The answer to a queue read says whether the queue holds more. The link publishes that state
/// before it hands the answer over; the other way round, now and then, the queue reader still
/// sees the state from before its read and asks an empty queue, which firmware refuses. The two
/// run on different threads, so many links read their queues side by side.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_queue_reader_never_asks_an_emptied_firmware_queue() {
    const LINKS: usize = 64;
    /// Fewer than the 256 identifiers a link answers within 5 s.
    const INDICATIONS: usize = 200;
    let radios: Vec<_> = (0..LINKS)
        .map(|_| {
            tokio::spawn(async move {
                let (host, mut firmware) = tokio::io::duplex(4096);
                let link = Link::open(host);
                let _pump = Task(link.pump());
                for _ in 0..INDICATIONS {
                    // One indication waits in the queue; its read answers that none is left.
                    let waiting = Frame {
                        command: 0x0e,
                        sequence: 0,
                        status: 0,
                        payload: vec![0x0a, 0],
                    };
                    deconz_wire::write(&mut firmware, &waiting).await.unwrap();
                    let read = deconz_wire::read(&mut firmware).await.unwrap();
                    assert_eq!(read.command, 0x17);
                    let answer = Frame {
                        sequence: read.sequence,
                        ..Frame::request(0x17, &[0x02])
                    };
                    deconz_wire::write(&mut firmware, &answer).await.unwrap();
                    let more = tokio::time::timeout(
                        Duration::from_millis(2),
                        deconz_wire::read(&mut firmware),
                    )
                    .await;
                    assert!(more.is_err(), "an emptied queue was read again");
                }
            })
        })
        .collect();
    for radio in radios {
        radio.await.unwrap();
    }
}
