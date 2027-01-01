#![cfg(feature = "radio-ezsp")]
#[path = "support/ports.rs"]
mod ports;
use std::{
    process::{Child, Command, Stdio},
    time::Duration,
};
use tokio::{net::TcpStream, time::Instant};
use zeesm::backends::ezsp_link::Link;
struct Emulator(Child);
impl Drop for Emulator {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
async fn start(args: &[&str]) -> (Emulator, TcpStream) {
    let port = ports::allocate();
    let address = format!("127.0.0.1:{port}");
    let child = Emulator(
        Command::new(env!("CARGO_BIN_EXE_zeesm-ezsp-emulator"))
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
            return (child, stream);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("EZSP emulator did not start");
}
#[tokio::test]
async fn native_ezsp_negotiates_version_and_status_widths() {
    for version in [13, 14, 16, 17, 18, 19] {
        let (_emulator, stream) = start(&[
            "--protocol-version",
            &version.to_string(),
            "--fragment",
            "--drop-first-ack",
            "--corrupt-first-response",
        ])
        .await;
        let link = Link::open(stream).await.unwrap();
        assert_eq!(link.version, version);
        assert_eq!(link.stack_version, 0x8432);
        assert!(
            link.successful(0x55, vec![4, 0x40], Instant::now() + Duration::from_secs(2))
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            link.request(0x26, vec![], Instant::now() + Duration::from_secs(2))
                .await
                .unwrap(),
            0x00124b0001abcdefu64.to_le_bytes()
        );
        link.close();
    }
    for version in [12, 15, 20] {
        let (_emulator, stream) = start(&["--protocol-version", &version.to_string()]).await;
        assert!(Link::open(stream).await.is_err());
    }
}
/// The overflow bit says the NCP dropped input since its previous response; the response
/// itself is intact, so it is used and counted while the link stays up.
#[tokio::test]
async fn native_ezsp_counts_overflow_and_rejects_wrong_command_and_stale_response() {
    let (_emulator, stream) = start(&["--overflow-response"]).await;
    let link = Link::open(stream).await.unwrap();
    let overflows = link.overflows();
    let before = *overflows.borrow();
    assert!(before >= 1, "{before}");
    assert_eq!(
        link.request(0x26, vec![], Instant::now() + Duration::from_secs(2))
            .await
            .unwrap(),
        0x00124b0001abcdefu64.to_le_bytes()
    );
    assert_eq!(*overflows.borrow(), before + 1);
    assert!(*link.health().borrow());
    link.close();
    // A response for another command closes the link at once. A response under a stale
    // sequence answers nothing: the caller's 300 ms deadline returns its error, and the link
    // closes when the 5 s silence window after ASH's acknowledgement ends, not sooner.
    for (fault, closes) in [
        (
            "--wrong-command",
            Duration::ZERO..Duration::from_millis(500),
        ),
        (
            "--stale-sequence",
            Duration::from_millis(4700)..Duration::from_millis(6000),
        ),
    ] {
        let (_emulator, stream) = start(&[fault]).await;
        let link = Link::open(stream).await.unwrap();
        let began = Instant::now();
        assert!(
            link.request(0x26, vec![], Instant::now() + Duration::from_millis(300))
                .await
                .is_err()
        );
        let mut health = link.health();
        if *health.borrow() {
            tokio::time::timeout(Duration::from_secs(7), health.changed())
                .await
                .unwrap()
                .unwrap();
        }
        assert!(!*health.borrow());
        let closed = began.elapsed();
        assert!(closes.contains(&closed), "{fault}: closed after {closed:?}");
    }
}

#[tokio::test]
async fn live_snapshot_reserves_sequence_capacity_for_foreground_requests() {
    let (_emulator, stream) = start(&[]).await;
    let link = Link::open(stream).await.unwrap();
    link.successful(
        2,
        zeesm::backends::ezsp_session::HOST_ENDPOINT.to_vec(),
        Instant::now() + Duration::from_secs(2),
    )
    .await
    .unwrap();
    link.successful(0x17, vec![0, 0], Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();
    let p = link
        .successful(0x28, vec![], Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();
    let ieee = link
        .request(0x26, vec![], Instant::now() + Duration::from_secs(2))
        .await
        .unwrap();
    let expected = zeesm::model::CoordinatorIdentity {
        coordinator_ieee: format!(
            "0x{:016x}",
            u64::from_le_bytes(ieee.as_slice().try_into().unwrap())
        ),
        extended_pan_id: format!("0x{:016x}", u64::from_le_bytes(p[1..9].try_into().unwrap())),
        pan_id: u16::from_le_bytes(p[9..11].try_into().unwrap()),
    };
    for _ in 0..220 {
        link.request(0x26, vec![], Instant::now() + Duration::from_secs(2))
            .await
            .unwrap();
    }
    let capture_link = link.clone();
    let capture = tokio::spawn(async move {
        zeesm::backends::ezsp_backup::capture_live(
            capture_link,
            &expected,
            Instant::now() + Duration::from_secs(12),
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !capture.is_finished(),
        "background read must wait while foreground IDs are reserved"
    );
    assert_eq!(
        link.request(0x26, vec![], Instant::now() + Duration::from_secs(1))
            .await
            .unwrap(),
        ieee
    );
    assert!(capture.await.unwrap().is_ok());
    assert!(*link.health().borrow());
    link.close();
}

#[tokio::test]
async fn exhausted_sequences_delay_requests_instead_of_failing() {
    let (_emulator, stream) = start(&[]).await;
    let link = Link::open(stream).await.unwrap();
    let began = Instant::now();
    // 256 answered sequences stay reserved for 5 s; the next request waits for one.
    for _ in 0..260 {
        link.request(0x26, vec![], Instant::now() + Duration::from_secs(10))
            .await
            .unwrap();
    }
    assert!(
        began.elapsed() >= Duration::from_secs(4),
        "sequences were reused early"
    );
    assert!(*link.health().borrow());
}
/// A request the NCP never answers, with nothing else arriving, still fails after 5 seconds
/// of silence although the caller allows 30.
#[tokio::test]
async fn unanswered_request_fails_after_five_silent_seconds() {
    let (_emulator, stream) = start(&["--unanswered", "38"]).await;
    let link = Link::open(stream).await.unwrap();
    let began = Instant::now();
    assert!(
        link.request(0x26, vec![], Instant::now() + Duration::from_secs(30))
            .await
            .is_err()
    );
    let waited = began.elapsed();
    assert!(
        waited >= Duration::from_millis(4900) && waited < Duration::from_secs(8),
        "{waited:?}"
    );
}
/// Callbacks keep arriving but the answer never does: each frame renews the silence bound,
/// and the caller's deadline still ends the wait.
#[tokio::test]
async fn chattering_ncp_without_an_answer_fails_at_the_callers_deadline() {
    let (_emulator, stream) = start(&["--unanswered", "38", "--chatter-ms", "200"]).await;
    let link = Link::open(stream).await.unwrap();
    let began = Instant::now();
    assert!(
        link.request(0x26, vec![], Instant::now() + Duration::from_secs(8))
            .await
            .is_err()
    );
    let waited = began.elapsed();
    assert!(
        waited >= Duration::from_millis(7900) && waited < Duration::from_secs(10),
        "{waited:?}"
    );
}
/// A start that ran out of time drops its link while a response is outstanding and the NCP
/// keeps sending callbacks: the coordinator session closes within about a second instead of
/// staying open until the request's own deadline.
#[tokio::test]
async fn abandoned_link_releases_the_session_while_callbacks_continue() {
    let (_emulator, stream) = start(&["--unanswered", "38", "--chatter-ms", "200"]).await;
    let link = Link::open(stream).await.unwrap();
    let mut health = link.health();
    let request = tokio::spawn({
        let link = link.clone();
        async move {
            link.request(0x26, vec![], Instant::now() + Duration::from_secs(30))
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    request.abort();
    drop(link);
    let released = tokio::time::timeout(Duration::from_secs(3), async {
        while *health.borrow() {
            if health.changed().await.is_err() {
                break;
            }
        }
    })
    .await;
    assert!(released.is_ok(), "the coordinator session stayed open");
    assert!(!*health.borrow());
}
