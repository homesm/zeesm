#![cfg(feature = "radio-znp")]
#[path = "support/ports.rs"]
mod ports;
use std::{
    process::{Child, Command, Stdio},
    time::Duration,
};
use tokio::net::TcpStream;
use zeesm::backends::{
    znp_link::Link,
    znp_wire::{AREQ, Frame, SYS, ZDO},
};
use zeesm::radio::Event;
struct Emulator(Child);
impl Drop for Emulator {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
async fn start(args: &[&str]) -> (Emulator, Link) {
    let port = ports::allocate();
    let address = format!("127.0.0.1:{port}");
    let child = Emulator(
        Command::new(env!("CARGO_BIN_EXE_zeesm-znp-emulator"))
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
    panic!("ZNP emulator did not start");
}
fn deadline() -> tokio::time::Instant {
    tokio::time::Instant::now() + Duration::from_secs(2)
}
async fn closed(link: &Link) {
    let mut health = link.health();
    tokio::time::timeout(Duration::from_secs(3), health.wait_for(|alive| !alive))
        .await
        .expect("the link did not end")
        .unwrap();
}
/// A connection that starts inside a frame: the emulator's first bytes are the end of a frame
/// whose false start byte the next frame completes. The deframer skips it; the indication
/// and the response behind it arrive.
#[tokio::test]
async fn a_connection_that_starts_inside_a_frame_keeps_its_frames() {
    let (_emulator, link) = start(&["--attach-mid-frame", "--fragment"]).await;
    let mut indications = link.subscribe();
    let ping = link.request(SYS, 1, vec![], deadline()).await.unwrap();
    assert_eq!(ping.payload, [0x59, 7]);
    let indication = indications.recv().await.unwrap();
    assert_eq!(
        (indication.kind, indication.subsystem, indication.command),
        (AREQ, ZDO, 0xc0)
    );
    assert!(*link.health().borrow());
}
/// A storm of announcements while the interview task is busy (the first interview waits for
/// an unanswered active-endpoint request) overflows an interview queue of two (the session's
/// device limit): the announcements that find it full are deferred, the link stays up, and
/// the queued interviews still run.
#[tokio::test]
async fn an_interview_queue_overflow_keeps_the_link() {
    let port = ports::allocate();
    let address = format!("127.0.0.1:{port}");
    let _emulator = Emulator(
        Command::new(env!("CARGO_BIN_EXE_zeesm-znp-emulator"))
            .args(["--listen", &address])
            .args(["--announce-storm", "4", "--drop-endpoint-requests", "1"])
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap(),
    );
    for _ in 0..100 {
        if TcpStream::connect(&address).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let config: zeesm::config::NetworkConfig = serde_json::from_value(serde_json::json!({
        "id": uuid::Uuid::new_v4(), "name": "ZNP interview queue", "backend": "znp",
        "transport": format!("tcp:{address}"), "mode": "attach"
    }))
    .unwrap();
    let (hub, mut events) = zeesm::radio::events::channel();
    let _worker = zeesm::backends::znp::start(config, 2, vec![], hub.network());
    let until = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let queued = tokio::time::timeout_at(until, events.recv())
            .await
            .expect("no interview ran after the storm")
            .unwrap();
        match queued.event {
            Event::Identity { permit, .. } => permit.send(Ok(())).unwrap(),
            Event::Offline { diagnostic, .. } => {
                panic!("the coordinator link ended: {diagnostic:?}")
            }
            // An interview completed after the storm, at least one unanswered request's
            // deadline (5 s) after the queue overflowed.
            Event::Device { descriptor, .. } => {
                assert_eq!(descriptor.ieee, "0x00124b0000000001");
                break;
            }
            _ => {}
        }
    }
}
#[tokio::test]
async fn native_mt_frames_fragmentation_and_asynchronous_interleaving() {
    assert_eq!(
        Frame::request(SYS, 1, vec![]).encode().unwrap(),
        vec![0xfe, 0, 0x21, 1, 0x20]
    );
    let (_emulator, link) = start(&["--fragment"]).await;
    let mut indications = link.subscribe();
    let ping = link.request(SYS, 1, vec![], deadline()).await.unwrap();
    assert_eq!(ping.payload, [0x59, 7]);
    let indication = indications.recv().await.unwrap();
    assert_eq!(
        (indication.kind, indication.subsystem, indication.command),
        (AREQ, ZDO, 0xc0)
    );
    assert_eq!(indication.payload, [9]);
    let mut jobs = vec![];
    for _ in 0..16 {
        let link = link.clone();
        jobs.push(tokio::spawn(async move {
            link.request(SYS, 2, vec![], deadline()).await.unwrap()
        }));
    }
    for job in jobs {
        assert_eq!(job.await.unwrap().payload, [2, 1, 3, 0, 0, 1, 0, 0, 0]);
    }
    assert!(
        link.request(SYS, 1, vec![0; 251], deadline())
            .await
            .is_err()
    );
}
/// A corrupt response is a framing error: it is skipped, so its request goes unanswered,
/// which ends the link at the request's deadline. Requests that expire end it too, without a
/// retry.
#[tokio::test]
async fn corrupt_mt_response_and_expired_request_close_link_without_retry() {
    let (_emulator, link) = start(&["--corrupt-first-response"]).await;
    assert!(link.request(SYS, 1, vec![], deadline()).await.is_err());
    closed(&link).await;
    let (_emulator, link) = start(&["--response-delay-ms", "500"]).await;
    let expires = tokio::time::Instant::now() + Duration::from_millis(100);
    let mut jobs = vec![];
    for _ in 0..40 {
        let link = link.clone();
        jobs.push(tokio::spawn(async move {
            link.request(SYS, 1, vec![], expires).await
        }));
    }
    for job in jobs {
        assert!(job.await.unwrap().is_err());
    }
    let mut health = link.health();
    if *health.borrow() {
        tokio::time::timeout(Duration::from_millis(500), health.changed())
            .await
            .unwrap()
            .unwrap();
    }
    assert!(!*health.borrow());
}
