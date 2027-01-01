//! One bounded SREQ owner; asynchronous indications remain available during requests.
//!
//! MT runs one synchronous request at a time and its responses carry no sequence, so the
//! owner writes the next request only after the previous one was answered. An RPC error
//! (SRSP 0x60 0x00) that arrives while a request is pending can only answer that request,
//! whatever command bytes it echoes, so it fails that request alone. A response for another
//! command, or one with no request pending, ends the link: the next response could otherwise
//! be taken for the wrong request. Only asynchronous frames (AREQ) reach subscribers.
//!
//! SYS_RESET_IND ends the link as an unexpected restart, except in two cases: it answers this
//! link's own reset (see [`Link::reset`]), or it arrives before the link's first response,
//! which makes it the boot of a coordinator that restarted just before the link opened.
use super::znp_wire::{self as wire, AREQ, Deframer, Frame, ReadError, SRSP, SYS};
use anyhow::{Context, Result, bail};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt},
    sync::{broadcast, mpsc, oneshot, watch},
    time::Instant,
};
/// SYS_RESET_IND: the coordinator (re)started.
const RESET_INDICATION: u8 = 0x80;
/// SYS_RESET_REQ (an AREQ) of type 1, a soft reset: length 1, SYS, command 0, checksum
/// 01^41^00^01.
const RESET_REQUEST: [u8; 6] = [0xfe, 0x01, 0x41, 0x00, 0x01, 0x41];
/// Writes one encoded frame by `until`; false when the transport failed or stalled.
async fn write<W: AsyncWrite + Unpin>(writer: &mut W, bytes: &[u8], until: Instant) -> bool {
    let written = tokio::time::timeout_at(until, async {
        writer.write_all(bytes).await?;
        writer.flush().await
    })
    .await;
    matches!(written, Ok(Ok(())))
}
/// The MT RPC error a coordinator answers a request with that it cannot process. MT runs one
/// request at a time, so the error answers the pending request whatever header it echoes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RpcError {
    /// The request's subsystem and command.
    pub subsystem: u8,
    pub command: u8,
    /// The error code: 1 invalid subsystem, 2 invalid command, 3 invalid parameter, 4 invalid
    /// length; `None` when the error frame carries no payload.
    pub code: Option<u8>,
    /// The bytes after the code, normally the request header the coordinator received.
    pub echo: Vec<u8>,
}
impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let reason = match self.code {
            Some(1) => "invalid subsystem",
            Some(2) => "command not supported",
            Some(3) => "invalid parameter",
            Some(4) => "invalid length",
            Some(_) => "unknown code",
            None => "no code",
        };
        write!(
            f,
            "MT RPC error {} ({reason}) for request {:02x}/{:02x}; the coordinator echoed {}",
            self.code
                .map_or_else(|| "-".to_owned(), |c| format!("0x{c:02x}")),
            self.subsystem,
            self.command,
            hex::encode(&self.echo)
        )
    }
}
impl std::error::Error for RpcError {}
/// How a reset ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Restart {
    /// The coordinator reported its restart on this link, which stays open; the payload of its
    /// SYS_RESET_IND (reason, transport revision, product, versions).
    Indicated(Vec<u8>),
    /// The transport closed while the coordinator restarted, as a USB device that
    /// re-enumerates does; the link ended and must be reopened.
    Closed,
}
struct Request {
    subsystem: u8,
    command: u8,
    /// The frame, checked and encoded once by [`Link::request`].
    bytes: Vec<u8>,
    deadline: Instant,
    reply: oneshot::Sender<Result<Frame>>,
}
struct Reset {
    deadline: Instant,
    reply: oneshot::Sender<Result<Restart>>,
}
enum Job {
    Request(Request),
    Reset(Reset),
}
struct Reader(tokio::task::JoinHandle<()>);
impl Drop for Reader {
    fn drop(&mut self) {
        self.0.abort();
    }
}
#[derive(Clone)]
pub struct Link {
    jobs: mpsc::Sender<Job>,
    indications: broadcast::Sender<Arc<Frame>>,
    alive: watch::Receiver<bool>,
    stop: Arc<tokio::sync::Notify>,
}
/// The owner's state between frames.
struct Owner {
    pending: Option<Request>,
    resetting: Option<Reset>,
    /// A response arrived on this link; a restart indication before it is the boot.
    answered: bool,
}
impl Owner {
    fn deadline(&self) -> Option<Instant> {
        self.pending
            .as_ref()
            .map(|r| r.deadline)
            .or(self.resetting.as_ref().map(|r| r.deadline))
    }
    /// Handles one frame; false ends the link.
    fn frame(&mut self, frame: Frame, bus: &broadcast::Sender<Arc<Frame>>) -> bool {
        match frame.kind {
            SRSP => {
                self.answered = true;
                let Some(request) = self.pending.take() else {
                    tracing::warn!(
                        subsystem = frame.subsystem,
                        command = frame.command,
                        "MT response without a pending request"
                    );
                    return false;
                };
                if frame.subsystem == 0 && frame.command == 0 {
                    let error = RpcError {
                        subsystem: request.subsystem,
                        command: request.command,
                        code: frame.payload.first().copied(),
                        echo: frame.payload.get(1..).unwrap_or_default().to_vec(),
                    };
                    let _ = request.reply.send(Err(error.into()));
                    return true;
                }
                if (frame.subsystem, frame.command) != (request.subsystem, request.command) {
                    let _ = request.reply.send(Err(anyhow::anyhow!(
                        "MT response correlation mismatch: {:02x}/{:02x} answered {:02x}/{:02x}",
                        frame.subsystem,
                        frame.command,
                        request.subsystem,
                        request.command
                    )));
                    return false;
                }
                let _ = request.reply.send(Ok(frame));
                true
            }
            AREQ => {
                let mut keep = true;
                if (frame.subsystem, frame.command) == (SYS, RESET_INDICATION) {
                    if let Some(reset) = self.resetting.take() {
                        let _ = reset
                            .reply
                            .send(Ok(Restart::Indicated(frame.payload.clone())));
                    } else if !self.answered {
                        tracing::debug!(
                            "Z-Stack reported its boot before the link's first response"
                        );
                    } else {
                        tracing::warn!("Z-Stack restarted unexpectedly");
                        keep = false;
                    }
                }
                let _ = bus.send(Arc::new(frame));
                keep
            }
            kind => {
                tracing::warn!(
                    kind,
                    subsystem = frame.subsystem,
                    command = frame.command,
                    "MT frame of a type the coordinator does not send ignored"
                );
                true
            }
        }
    }
}
impl Link {
    pub fn open<T: AsyncRead + AsyncWrite + Unpin + Send + 'static>(stream: T) -> Self {
        let (mut reader, mut writer) = tokio::io::split(stream);
        let (frames, mut incoming) = mpsc::channel::<Result<Frame, ReadError>>(64);
        let reader = Reader(crate::logging::spawn(async move {
            let mut deframer = Deframer::new();
            loop {
                let frame = deframer.read(&mut reader).await;
                let failed = frame.is_err();
                if frames.send(frame).await.is_err() || failed {
                    break;
                }
            }
        }));
        let (jobs, mut rx) = mpsc::channel::<Job>(32);
        let (indications, _) = broadcast::channel(128);
        let bus = indications.clone();
        let (live, alive) = watch::channel(true);
        let stop = Arc::new(tokio::sync::Notify::new());
        let stopping = stop.clone();
        crate::logging::spawn(async move {
            let _reader = reader;
            let mut owner = Owner {
                pending: None,
                resetting: None,
                answered: false,
            };
            // Whether the transport closed (rather than the input failing or a deadline).
            let mut closed = false;
            loop {
                let deadline = owner.deadline();
                tokio::select! {
                    _ = stopping.notified() => break,
                    input = incoming.recv() => match input {
                        Some(Ok(frame)) => {
                            if !owner.frame(frame, &bus) {
                                break;
                            }
                        }
                        Some(Err(ReadError::Closed(error))) => {
                            tracing::debug!(%error, "MT transport closed");
                            closed = true;
                            break;
                        }
                        Some(Err(error)) => {
                            tracing::warn!(%error, "MT link ended");
                            break;
                        }
                        None => break,
                    },
                    job = rx.recv(), if deadline.is_none() => match job {
                        None => break,
                        Some(Job::Request(request)) => {
                            if request.reply.is_closed() {
                                continue;
                            }
                            if Instant::now() >= request.deadline {
                                let _ = request.reply.send(Err(anyhow::anyhow!(
                                    "MT request expired before transmission"
                                )));
                                continue;
                            }
                            if !write(&mut writer, &request.bytes, request.deadline).await {
                                let _ = request.reply.send(Err(anyhow::anyhow!("MT write failed")));
                                break;
                            }
                            owner.pending = Some(request);
                        }
                        Some(Job::Reset(reset)) => {
                            if !write(&mut writer, &RESET_REQUEST, reset.deadline).await {
                                let _ = reset.reply.send(Err(anyhow::anyhow!("MT write failed")));
                                break;
                            }
                            owner.resetting = Some(reset);
                        }
                    },
                    _ = async {
                        match deadline {
                            Some(at) => tokio::time::sleep_until(at).await,
                            None => std::future::pending::<()>().await,
                        }
                    } => break,
                }
            }
            let _ = live.send(false);
            if let Some(request) = owner.pending {
                let _ = request.reply.send(Err(anyhow::anyhow!(
                    "MT link closed or response deadline elapsed"
                )));
            }
            if let Some(reset) = owner.resetting {
                let _ = reset.reply.send(if closed {
                    Ok(Restart::Closed)
                } else {
                    Err(anyhow::anyhow!(
                        "the coordinator did not report its restart before the deadline"
                    ))
                });
            }
        });
        Self {
            jobs,
            indications,
            alive,
            stop,
        }
    }
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<Frame>> {
        self.indications.subscribe()
    }
    pub fn health(&self) -> watch::Receiver<bool> {
        self.alive.clone()
    }
    pub fn close(&self) {
        self.stop.notify_one();
    }
    /// One SREQ and its SRSP.
    pub async fn request(
        &self,
        subsystem: u8,
        command: u8,
        payload: Vec<u8>,
        deadline: Instant,
    ) -> Result<Frame> {
        self.request_slice(subsystem, command, &payload, deadline)
            .await
    }
    /// One SREQ and its SRSP, the payload borrowed (a caller that may send it again keeps it).
    /// The frame is checked and encoded here, once; the owner writes those bytes.
    pub async fn request_slice(
        &self,
        subsystem: u8,
        command: u8,
        payload: &[u8],
        deadline: Instant,
    ) -> Result<Frame> {
        if !*self.alive.borrow() {
            bail!("MT link is closed");
        }
        let bytes = wire::encode(wire::SREQ, subsystem, command, payload)?;
        let (tx, rx) = oneshot::channel();
        let deadline = deadline.min(Instant::now() + response_limit(subsystem, command));
        let allowed = deadline.saturating_duration_since(Instant::now());
        self.jobs
            .try_send(Job::Request(Request {
                subsystem,
                command,
                bytes,
                deadline,
                reply: tx,
            }))
            .map_err(|_| anyhow::anyhow!("MT request queue unavailable"))?;
        tokio::time::timeout_at(deadline, rx)
            .await
            .with_context(|| {
                format!(
                    "no SRSP to {} within {} ms",
                    RequestName(subsystem, command),
                    allowed.as_millis()
                )
            })?
            .context("MT request owner stopped")?
    }
    /// Soft reset: SYS_RESET_REQ (an AREQ), then wait until `deadline` for the coordinator's
    /// SYS_RESET_IND on this link, which stays open. When the transport closes instead (a USB
    /// device that re-enumerates), [`Restart::Closed`] says the link must be reopened; no
    /// indication before the deadline fails the reset and ends the link.
    pub async fn reset(&self, deadline: Instant) -> Result<Restart> {
        if !*self.alive.borrow() {
            bail!("MT link is closed");
        }
        let (tx, rx) = oneshot::channel();
        self.jobs
            .try_send(Job::Reset(Reset {
                deadline,
                reply: tx,
            }))
            .map_err(|_| anyhow::anyhow!("MT request queue unavailable"))?;
        rx.await.context("MT request owner stopped")?
    }
}

/// ZDO_STARTUP_FROM_APP: Z-Stack resumes its saved network.
pub const STARTUP_FROM_APP: u8 = 0x40;
/// How long StartupFromApp may take to answer: Z-Stack answers once it has restored and started
/// its network, which took longer than 5 s on a CC2674P10 right after a restore (2026-10-17);
/// zigbee-herdsman 4320ae9 allows it and BDB commissioning 40 s (`znp.ts`).
pub const STARTUP_REPLY: Duration = Duration::from_secs(40);
/// The longest wait for a response; past it the link ends, because MT has no sequence and a late
/// response would be taken for the next request's.
/// An MT request by subsystem and command, `SYS 0x01 (ping)`, so a timeout says which request
/// went unanswered; the requests whose timeouts mean different things are named.
struct RequestName(u8, u8);
impl std::fmt::Display for RequestName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let RequestName(subsystem, command) = *self;
        match subsystem {
            wire::SYS => write!(f, "SYS")?,
            wire::AF => write!(f, "AF")?,
            wire::ZDO => write!(f, "ZDO")?,
            wire::UTIL => write!(f, "UTIL")?,
            other => write!(f, "subsystem 0x{other:02x}")?,
        }
        write!(f, " 0x{command:02x}")?;
        match (subsystem, command) {
            (wire::SYS, 0x01) => write!(f, " (ping)"),
            (wire::SYS, 0x02) => write!(f, " (version)"),
            (wire::AF, 0x01) => write!(f, " (data request)"),
            _ => Ok(()),
        }
    }
}
fn response_limit(subsystem: u8, command: u8) -> Duration {
    if (subsystem, command) == (wire::ZDO, STARTUP_FROM_APP) {
        STARTUP_REPLY
    } else {
        Duration::from_secs(5)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::backends::znp_wire::{SREQ, UTIL, ZDO};
    use tokio::io::DuplexStream;
    #[test]
    fn a_timeout_names_the_request_that_went_unanswered() {
        assert_eq!(RequestName(wire::SYS, 0x01).to_string(), "SYS 0x01 (ping)");
        assert_eq!(
            RequestName(wire::SYS, 0x02).to_string(),
            "SYS 0x02 (version)"
        );
        assert_eq!(
            RequestName(wire::AF, 0x01).to_string(),
            "AF 0x01 (data request)"
        );
        assert_eq!(RequestName(UTIL, 0x40).to_string(), "UTIL 0x40");
        assert_eq!(RequestName(0x0f, 0x01).to_string(), "subsystem 0x0f 0x01");
    }
    /// The coordinator's end of a link.
    struct Coordinator {
        stream: DuplexStream,
        deframer: Deframer,
    }
    impl Coordinator {
        fn open() -> (Link, Self) {
            let (host, stream) = tokio::io::duplex(4096);
            (
                Link::open(host),
                Self {
                    stream,
                    deframer: Deframer::new(),
                },
            )
        }
        /// The next frame the host wrote, within 5 s.
        async fn next(&mut self) -> Frame {
            tokio::time::timeout(Duration::from_secs(5), self.deframer.read(&mut self.stream))
                .await
                .expect("the host sent no frame")
                .unwrap()
        }
        async fn send(&mut self, kind: u8, subsystem: u8, command: u8, payload: &[u8]) {
            let bytes = wire::encode(kind, subsystem, command, payload).unwrap();
            self.raw(&bytes).await;
        }
        async fn raw(&mut self, bytes: &[u8]) {
            self.stream.write_all(bytes).await.unwrap();
        }
        /// Reads the host's SYS_PING and answers it with capabilities 0x007F.
        async fn ping(&mut self) {
            let ping = self.next().await;
            assert_eq!((ping.kind, ping.subsystem, ping.command), (SREQ, SYS, 1));
            self.send(SRSP, SYS, 1, &[0x7f, 0]).await;
        }
    }
    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(2)
    }
    async fn ping(link: &Link) -> Result<Frame> {
        link.request(SYS, 1, vec![], soon()).await
    }
    async fn closed(link: &Link) {
        let mut health = link.health();
        tokio::time::timeout(Duration::from_secs(2), health.wait_for(|alive| !alive))
            .await
            .expect("the link did not end")
            .unwrap();
    }
    /// An RPC error answers the pending request even when the command bytes it echoes differ
    /// from the request's (here the command byte arrived damaged); that request fails with the
    /// code and the echo, and the link stays up. An RPC error without a payload fails its
    /// request too.
    #[tokio::test]
    async fn an_rpc_error_fails_only_its_request_whatever_its_echo() {
        let (link, mut znp) = Coordinator::open();
        let (answer, ()) =
            tokio::join!(link.request(UTIL, 0x41, vec![0x78, 0x56], soon()), async {
                let request = znp.next().await;
                assert_eq!(
                    (request.kind, request.subsystem, request.command),
                    (SREQ, UTIL, 0x41)
                );
                znp.send(SRSP, 0, 0, &[2, 0x27, 0x99]).await;
            });
        let error = answer.unwrap_err();
        assert_eq!(
            error.downcast_ref::<RpcError>(),
            Some(&RpcError {
                subsystem: UTIL,
                command: 0x41,
                code: Some(2),
                echo: vec![0x27, 0x99],
            }),
            "{error:#}"
        );
        assert!(*link.health().borrow());
        let (answer, ()) = tokio::join!(ping(&link), znp.ping());
        assert_eq!(answer.unwrap().payload, [0x7f, 0]);
        let (answer, ()) = tokio::join!(link.request(UTIL, 0x40, vec![0; 8], soon()), async {
            znp.next().await;
            znp.send(SRSP, 0, 0, &[]).await;
        });
        let error = answer.unwrap_err();
        assert_eq!(error.downcast_ref::<RpcError>().unwrap().code, None);
        let (answer, ()) = tokio::join!(ping(&link), znp.ping());
        assert!(answer.is_ok());
    }
    /// StartupFromApp is answered when Z-Stack has started its network, here after 6 s, and the
    /// link waits for it; any other request still gives up after 5 s and ends the link.
    #[tokio::test(start_paused = true)]
    async fn startup_from_app_may_answer_late_and_other_requests_may_not() {
        let (link, mut znp) = Coordinator::open();
        let (started, ()) = tokio::join!(
            link.request(
                ZDO,
                STARTUP_FROM_APP,
                vec![100, 0],
                Instant::now() + STARTUP_REPLY
            ),
            async {
                let request = znp.next().await;
                assert_eq!(
                    (request.subsystem, request.command),
                    (ZDO, STARTUP_FROM_APP)
                );
                tokio::time::sleep(Duration::from_secs(6)).await;
                znp.send(SRSP, ZDO, STARTUP_FROM_APP, &[0]).await;
            }
        );
        assert_eq!(started.unwrap().payload, [0]);
        let (late, ()) = tokio::join!(
            link.request(SYS, 1, vec![], Instant::now() + STARTUP_REPLY),
            async {
                znp.next().await;
                tokio::time::sleep(Duration::from_secs(6)).await;
            }
        );
        // The error names the request that went unanswered and the time it had.
        assert_eq!(
            format!("{}", late.unwrap_err()),
            "no SRSP to SYS 0x01 (ping) within 5000 ms"
        );
        closed(&link).await;
    }
    /// A response for another command still ends the link: MT carries no sequence, so the
    /// next response could be taken for the wrong request.
    #[tokio::test]
    async fn a_response_for_another_command_ends_the_link() {
        let (link, mut znp) = Coordinator::open();
        let (answer, ()) = tokio::join!(ping(&link), async {
            znp.next().await;
            znp.send(SRSP, SYS, 2, &[2, 1, 2, 7, 1]).await;
        });
        assert!(answer.is_err());
        closed(&link).await;
    }
    /// POLL and SREQ frames from the coordinator are ignored; subscribers get AREQ frames only.
    #[tokio::test]
    async fn only_asynchronous_frames_reach_subscribers() {
        let (link, mut znp) = Coordinator::open();
        let mut subscriber = link.subscribe();
        znp.send(0, SYS, 0x99, &[1]).await;
        znp.send(SREQ, SYS, 1, &[]).await;
        znp.send(AREQ, ZDO, 0xc0, &[9]).await;
        let frame = subscriber.recv().await.unwrap();
        assert_eq!(
            (
                frame.kind,
                frame.subsystem,
                frame.command,
                frame.payload.clone()
            ),
            (AREQ, ZDO, 0xc0, vec![9])
        );
        let (answer, ()) = tokio::join!(ping(&link), znp.ping());
        assert!(answer.is_ok());
        assert!(subscriber.try_recv().is_err());
    }
    /// A damaged frame and a false start byte before the response are skipped; the request
    /// gets its answer and the link stays up.
    #[tokio::test]
    async fn framing_errors_are_skipped_and_the_request_answered() {
        let (link, mut znp) = Coordinator::open();
        let (answer, ()) = tokio::join!(ping(&link), async {
            znp.next().await;
            let mut damaged = wire::encode(AREQ, ZDO, 0xc0, &[9]).unwrap();
            *damaged.last_mut().unwrap() ^= 1;
            znp.raw(&damaged).await;
            // The tail of a frame whose start byte names a length the response completes.
            znp.raw(&[0xfe, 0x05, 0x21, 0x01]).await;
            znp.send(SRSP, SYS, 1, &[0x7f, 0]).await;
        });
        assert_eq!(answer.unwrap().payload, [0x7f, 0]);
        assert!(*link.health().borrow());
    }
    /// More than the discard bound without a valid frame ends the link and fails the request.
    #[tokio::test]
    async fn a_run_of_garbage_fails_the_link() {
        let (link, mut znp) = Coordinator::open();
        let (answer, ()) = tokio::join!(ping(&link), async {
            znp.next().await;
            znp.raw(&[0x00; wire::DISCARD_LIMIT + 1]).await;
        });
        assert!(answer.is_err());
        closed(&link).await;
    }
    /// The reset keeps the stream and waits for SYS_RESET_IND; the link then carries requests.
    #[tokio::test]
    async fn a_reset_waits_for_the_restart_indication_and_keeps_the_link() {
        let (link, mut znp) = Coordinator::open();
        let (answer, ()) = tokio::join!(ping(&link), znp.ping());
        assert!(answer.is_ok());
        let indication = [0, 2, 1, 2, 7, 1];
        let (restart, ()) = tokio::join!(link.reset(soon()), async {
            let reset = znp.next().await;
            assert_eq!(reset.encode().unwrap(), RESET_REQUEST);
            assert_eq!(
                RESET_REQUEST.to_vec(),
                wire::encode(AREQ, SYS, 0, &[1]).unwrap()
            );
            // Frames before the indication do not end the reset.
            znp.send(AREQ, ZDO, 0xc0, &[0]).await;
            znp.send(AREQ, SYS, 0x80, &indication).await;
        });
        assert_eq!(restart.unwrap(), Restart::Indicated(indication.to_vec()));
        let (answer, ()) = tokio::join!(ping(&link), znp.ping());
        assert!(answer.is_ok());
        assert!(*link.health().borrow());
    }
    /// A transport that closes during the reset says the link must be reopened; one that
    /// stays silent fails the reset at its deadline.
    #[tokio::test]
    async fn a_reset_reports_a_closed_transport_and_fails_without_an_indication() {
        let (link, mut znp) = Coordinator::open();
        let (restart, ()) = tokio::join!(link.reset(soon()), async move {
            znp.next().await;
            // The transport closes, as a USB device that re-enumerates does.
            drop(znp);
        });
        assert_eq!(restart.unwrap(), Restart::Closed);
        closed(&link).await;
        let (link, mut znp) = Coordinator::open();
        let until = Instant::now() + Duration::from_millis(200);
        let (restart, ()) = tokio::join!(link.reset(until), async {
            znp.next().await;
        });
        assert!(restart.is_err());
        assert!(Instant::now() >= until);
        closed(&link).await;
    }
    /// A restart indication before the link's first response is the coordinator's boot; after
    /// a response, one this link did not ask for is an unexpected restart and ends it.
    #[tokio::test]
    async fn a_restart_indication_before_the_first_response_is_the_boot() {
        let (link, mut znp) = Coordinator::open();
        let mut subscriber = link.subscribe();
        znp.send(AREQ, SYS, 0x80, &[0, 2, 1, 2, 7, 1]).await;
        let (answer, ()) = tokio::join!(ping(&link), znp.ping());
        assert!(answer.is_ok());
        assert_eq!(subscriber.recv().await.unwrap().command, 0x80);
        assert!(*link.health().borrow());
        znp.send(AREQ, SYS, 0x80, &[0, 2, 1, 2, 7, 1]).await;
        closed(&link).await;
    }
}
