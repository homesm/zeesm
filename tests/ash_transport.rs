#![cfg(feature = "radio-ezsp")]
use std::{
    process::{Child, Command, Stdio},
    time::Duration,
};
use tokio::{net::TcpStream, time::Instant};
use zeesm::backends::{ash_link::Link, ash_wire::Frame};
struct Emulator(Child);
impl Drop for Emulator {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
async fn start(args: &[&str]) -> (Emulator, Link) {
    let dir = tempfile::tempdir().unwrap();
    let ready = dir.path().join("ready");
    let child = Emulator(
        Command::new(env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"))
            .args(["--listen", "127.0.0.1:0", "--echo-fixture", "--ready-file"])
            .arg(&ready)
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    for _ in 0..100 {
        if let Ok(address) = std::fs::read_to_string(&ready)
            && let Ok(stream) = TcpStream::connect(&address).await
        {
            stream.set_nodelay(true).unwrap();
            return (child, Link::open(stream).await.unwrap());
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("ASH emulator did not start");
}
#[tokio::test]
async fn native_ash_golden_frames_fragmentation_and_duplicate_suppression() {
    assert_eq!(
        Frame {
            control: 0xc0,
            data: vec![]
        }
        .encode()
        .unwrap(),
        [0xc0, 0x38, 0xbc, 0x7e]
    );
    assert_eq!(
        Frame {
            control: 0x81,
            data: vec![]
        }
        .encode()
        .unwrap(),
        [0x81, 0x60, 0x59, 0x7e]
    );
    assert_eq!(
        Frame {
            control: 0x25,
            data: vec![0, 0, 0, 2]
        }
        .encode()
        .unwrap(),
        [0x25, 0x42, 0x21, 0xa8, 0x56, 0xa6, 9, 0x7e]
    );
    let (_emulator, link) = start(&["--fragment", "--duplicate-first-response"]).await;
    let mut responses = link.subscribe();
    link.send(
        vec![0, 0, 0, 0x7e, 0x7d, 0x11, 0x13, 0x18, 0x1a],
        Instant::now() + Duration::from_secs(2),
    )
    .await
    .unwrap();
    assert_eq!(
        **responses.recv().await.unwrap(),
        [0, 0x80, 1, 0x7e, 0x7d, 0x11, 0x13, 0x18, 0x1a]
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), responses.recv())
            .await
            .is_err()
    );
    for seq in 1..20 {
        link.send(vec![seq, 0, 0], Instant::now() + Duration::from_secs(2))
            .await
            .unwrap();
        assert_eq!(**responses.recv().await.unwrap(), [seq, 0x80, seq + 1]);
    }
}
#[tokio::test]
async fn native_ash_lost_ack_nak_and_corrupt_reply_do_not_duplicate_execution() {
    for arg in [
        "--drop-first-ack",
        "--nak-first-frame",
        "--corrupt-first-response",
    ] {
        let (_emulator, link) = start(&[arg]).await;
        let mut responses = link.subscribe();
        link.send(vec![0, 0, 0], Instant::now() + Duration::from_secs(3))
            .await
            .unwrap();
        let response = tokio::time::timeout(Duration::from_secs(2), responses.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(**response, [0, 0x80, 1]);
    }
    let (_emulator, link) = start(&["--never-ack"]).await;
    assert!(
        link.send(vec![0, 0, 0], Instant::now() + Duration::from_millis(1100))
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
