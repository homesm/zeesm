#![cfg(feature = "radio-xbee")]
#[path = "support/ports.rs"]
mod ports;
use std::{
    process::{Child, Command, Stdio},
    time::Duration,
};
use tokio::{net::TcpStream, time::Instant};
use zeesm::backends::{xbee_link::Link, xbee_wire::Frame};
struct Emulator(Child);
impl Drop for Emulator {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
async fn start(mode: u8, args: &[&str]) -> (Emulator, Link) {
    let port = ports::allocate();
    let address = format!("127.0.0.1:{port}");
    let child = Emulator(
        Command::new(env!("CARGO_BIN_EXE_zeesm-xbee-emulator"))
            .args(["--listen", &address, "--api-mode", &mode.to_string()])
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    for _ in 0..100 {
        if let Ok(stream) = TcpStream::connect(&address).await {
            stream.set_nodelay(true).unwrap();
            return (child, Link::open(stream, mode == 2));
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("XBee emulator did not start");
}
fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(2)
}
#[tokio::test]
async fn native_api_modes_fragmentation_escaping_and_correlation() {
    assert_eq!(
        Frame {
            data: vec![8, 1, 0x56, 0x52]
        }
        .encode(false)
        .unwrap(),
        [0x7e, 0, 4, 8, 1, 0x56, 0x52, 0x4e]
    );
    assert_eq!(
        Frame {
            data: vec![8, 0x11, 0x56, 0x52]
        }
        .encode(true)
        .unwrap(),
        [0x7e, 0, 4, 8, 0x7d, 0x31, 0x56, 0x52, 0x3e]
    );
    for mode in [1, 2] {
        let (_emulator, link) = start(mode, &["--fragment"]).await;
        let mut indications = link.subscribe();
        assert_eq!(
            link.at(*b"VR", &[], deadline()).await.unwrap(),
            [0x40, 0x6d]
        );
        assert_eq!(indications.recv().await.unwrap().data, [0x8a, 2]);
        assert_eq!(
            link.at(*b"SL", &[], deadline()).await.unwrap(),
            [0x40, 0x7e, 0x11, 0x13]
        );
        let mut jobs = vec![];
        for _ in 0..16 {
            let link = link.clone();
            jobs.push(tokio::spawn(async move {
                link.at(*b"AP", &[], deadline()).await.unwrap()
            }));
        }
        for job in jobs {
            assert_eq!(job.await.unwrap(), [mode]);
        }
        assert!(link.request(vec![8; 513], deadline()).await.is_err());
    }
}
#[tokio::test]
async fn corruption_mismatched_command_and_timeout_close_without_retry() {
    for args in [
        &["--corrupt-first-response"][..],
        &["--wrong-command"][..],
        &["--response-delay-ms", "500"][..],
    ] {
        let (_emulator, link) = start(2, args).await;
        assert!(
            link.at(*b"VR", &[], Instant::now() + Duration::from_millis(100))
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
        assert!(link.at(*b"VR", &[], deadline()).await.is_err());
    }
}

#[tokio::test]
async fn exhausted_frame_identifiers_delay_requests_instead_of_failing() {
    let (_emulator, link) = start(1, &[]).await;
    let began = Instant::now();
    // 255 answered frame IDs stay reserved for 5 s; the next request waits for one.
    for _ in 0..258 {
        link.at(*b"VR", &[], Instant::now() + Duration::from_secs(10))
            .await
            .unwrap();
    }
    assert!(
        began.elapsed() >= Duration::from_secs(4),
        "frame IDs were reused early"
    );
    assert!(*link.health().borrow());
}
