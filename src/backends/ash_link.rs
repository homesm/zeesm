//! A bounded ASH v2 owner (UG101): one DATA frame in flight, an adaptive acknowledgement
//! timer, the reject condition, and link-level retransmission that keeps frame identity.
use super::ash_wire::{self as wire, Frame};
use age::secrecy::zeroize::Zeroizing;
use anyhow::{Context, Result, bail};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncWrite, AsyncWriteExt},
    sync::{broadcast, mpsc, oneshot, watch},
    time::Instant,
};
/// UG101 acknowledgement timer t_rx_ack: its first value and its bounds.
const ACK_INITIAL: Duration = Duration::from_millis(1600);
const ACK_MIN: Duration = Duration::from_millis(400);
const ACK_MAX: Duration = Duration::from_millis(3200);
/// Acknowledgement timeouts one DATA frame may take, each followed by a retransmission; the
/// next timeout fails the link.
const MAX_TIMEOUTS: u8 = 4;
/// The longest a DATA frame stays unacknowledged once sent: the fifth timeout with t_rx_ack at
/// its longest (5 x 3.2 s). It also bounds a run of NAKs, which use no timeout.
const IN_FLIGHT: Duration =
    Duration::from_millis(ACK_MAX.as_millis() as u64 * (MAX_TIMEOUTS as u64 + 1));
/// How long the host waits for RSTACK before it sends the reset again (UG101 T_RSTACK_MAX):
/// a slow but working NCP is not reset twice.
const RSTACK_WAIT: Duration = Duration::from_millis(3200);
/// The RSTACK reset code of a reset the host asked for with RST.
const SOFTWARE_RESET: u8 = 0x0b;
/// Damaged frames in a row before the link fails.
const DAMAGED_FRAMES: u8 = 8;
/// One transport read fills up to this many bytes; frames are parsed from the buffer.
const READ_BUFFER: usize = 256;
struct Request {
    data: Zeroizing<Vec<u8>>,
    /// The frame must be sent by then; once sent, UG101's retransmissions bound it.
    deadline: Instant,
    reply: oneshot::Sender<Result<()>>,
}
struct Pending {
    request: Request,
    number: u8,
    /// When the frame was first sent; `None` once it was sent again, because the
    /// acknowledgement of a retransmitted frame does not measure the link.
    first: Option<Instant>,
    timeouts: u8,
    retry: Instant,
    /// `IN_FLIGHT` after the first transmission: the link fails if the frame is still
    /// unacknowledged then.
    until: Instant,
}
/// What the NCP did that the link survives, for the coordinator's diagnostics. A network keeps
/// one set across its reconnections.
#[derive(Default)]
pub struct Counters {
    /// ACK and NAK frames with nRdy set: the NCP's receive buffers were full.
    not_ready: AtomicU64,
    /// ACK and NAK frames with the reserved bit set, discarded.
    reserved: AtomicU64,
}
impl Counters {
    pub fn not_ready(&self) -> u64 {
        self.not_ready.load(Ordering::Relaxed)
    }
    pub fn reserved(&self) -> u64 {
        self.reserved.load(Ordering::Relaxed)
    }
}
/// t_rx_ack: 7/8 of itself plus half of each acknowledgement time measured for a first
/// transmission, doubled by every timeout, kept between 0.4 and 3.2 s.
struct AckTimer {
    period: Duration,
}
impl AckTimer {
    fn new() -> Self {
        Self {
            period: ACK_INITIAL,
        }
    }
    fn acknowledged(&mut self, measured: Duration) {
        self.period = (self.period * 7 / 8 + measured / 2).clamp(ACK_MIN, ACK_MAX);
    }
    fn timed_out(&mut self) {
        self.period = (self.period * 2).min(ACK_MAX);
    }
}
/// The meaning of an RSTACK reset code or an ERROR code (UG101 reset and error codes, names
/// as bellows aea9248 lists them).
struct Code(u8);
impl std::fmt::Display for Code {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let name = match self.0 {
            0x00 => "unknown reason",
            0x01 => "external reset",
            0x02 => "power-on reset",
            0x03 => "watchdog reset",
            0x06 => "assert",
            0x09 => "bootloader reset",
            0x0b => "software reset",
            0x51 => "acknowledgement timeouts exceeded",
            0x80 => "chip-specific error",
            _ => "unlisted code",
        };
        write!(f, "code {:#04x} ({name})", self.0)
    }
}
struct Reader(tokio::task::JoinHandle<()>);
impl Drop for Reader {
    fn drop(&mut self) {
        self.0.abort();
    }
}
#[derive(Clone)]
pub struct Link {
    requests: mpsc::Sender<Request>,
    frames: broadcast::Sender<Arc<Zeroizing<Vec<u8>>>>,
    alive: watch::Receiver<bool>,
    stop: Arc<tokio::sync::Notify>,
    counters: Arc<Counters>,
}
/// The owner task's protocol state.
struct Owner {
    pending: Option<Pending>,
    sent: u8,
    received: u8,
    damaged: u8,
    /// Reject condition: a NAK was sent and no in-sequence DATA frame has arrived since.
    reject: bool,
    /// The NCP sent a frame other than RSTACK since the link opened.
    heard: bool,
    /// The link started over once after an RSTACK of its own reset (`receive`).
    restarted: bool,
    timer: AckTimer,
    counters: Arc<Counters>,
}
impl Owner {
    async fn receive<W: AsyncWrite + Unpin>(
        &mut self,
        frame: Option<Frame>,
        writer: &mut W,
        bus: &broadcast::Sender<Arc<Zeroizing<Vec<u8>>>>,
    ) -> Result<()> {
        let Some(mut frame) = frame else {
            self.damaged += 1;
            if self.damaged > DAMAGED_FRAMES {
                bail!("ASH damaged-frame budget exhausted");
            }
            return self.refuse(writer).await;
        };
        let control = frame.control;
        if wire::reserved(control) {
            // An ACK or NAK with the reserved bit 4 set and an intact CRC: a protocol
            // violation, not line noise. It is discarded as an invalid frame (one NAK per
            // reject condition) and counted; it uses no damaged-frame budget, so it never ends
            // the link.
            let count = self.counters.reserved.fetch_add(1, Ordering::Relaxed) + 1;
            if count == 1 || count.is_multiple_of(100) {
                tracing::warn!(
                    count,
                    control = %format_args!("{control:#04x}"),
                    "ASH control byte with a reserved bit discarded"
                );
            } else {
                tracing::debug!(
                    count,
                    control = %format_args!("{control:#04x}"),
                    "ASH control byte with a reserved bit discarded"
                );
            }
            return self.refuse(writer).await;
        }
        self.damaged = 0;
        match control {
            // An NCP whose RTS input is held inactive cannot send, so the RSTACK of a reset
            // asked for then waits in its queue, and the next link's handshake takes it for the
            // answer to its own RST. The answer to that RST is a second software reset before
            // the NCP sends anything else, and the NCP dropped what was sent in between: the
            // link starts over once and sends its pending frame again at once.
            0xc1 if frame.data[1] == SOFTWARE_RESET && !self.heard && !self.restarted => {
                self.restarted = true;
                self.received = 0;
                self.reject = false;
                tracing::debug!("NCP answered the link's reset after the handshake; starting over");
                if let Some(p) = self.pending.as_mut() {
                    p.first = None;
                    resend(p, self.received, writer).await?;
                    p.retry = Instant::now() + self.timer.period;
                }
                return Ok(());
            }
            0xc1 => bail!("NCP reset ({})", Code(frame.data[1])),
            0xc2 => bail!("NCP failed with ASH error {}", Code(frame.data[1])),
            0xc0.. => bail!("unexpected ASH reset request from the NCP"),
            _ => self.heard = true,
        }
        // ACK and NAK: bit 3 (nRdy) says the NCP's receive buffers are full, which a host with
        // one frame in flight only counts.
        if control >= 0x80 && control & 0x08 != 0 {
            let count = self.counters.not_ready.fetch_add(1, Ordering::Relaxed) + 1;
            tracing::debug!(count, "NCP not ready to receive");
        }
        self.acknowledge(control & 7)?;
        if control < 0x80 {
            let number = (control >> 4) & 7;
            if number == self.received {
                self.received = (self.received + 1) & 7;
                self.reject = false;
                let _ = bus.send(Arc::new(Zeroizing::new(std::mem::take(&mut frame.data))));
                control_write(writer, 0x80 | self.received).await?;
            } else if control & 0x08 != 0 && number == self.received.wrapping_sub(1) & 7 {
                // The NCP missed the acknowledgement of the previous frame and sent it again.
                control_write(writer, 0x80 | self.received).await?;
            } else {
                self.refuse(writer).await?;
            }
        } else if control & 0xe0 == 0xa0
            && let Some(p) = self.pending.as_mut()
        {
            // A NAK asks for the frame again at once; it uses no timeout.
            p.first = None;
            resend(p, self.received, writer).await?;
            p.retry = Instant::now() + self.timer.period;
        }
        Ok(())
    }
    /// Process the acknowledgement number every valid frame carries.
    fn acknowledge(&mut self, ack: u8) -> Result<()> {
        if let Some(p) = self
            .pending
            .take_if(|p| ack == (p.number.wrapping_add(1) & 7))
        {
            if let Some(first) = p.first {
                self.timer.acknowledged(first.elapsed());
            }
            self.sent = (self.sent + 1) & 7;
            let _ = p.request.reply.send(Ok(()));
        } else if let Some(p) = &self.pending {
            if ack != p.number {
                bail!("ASH acknowledgement out of sequence");
            }
        } else if ack != self.sent {
            bail!("ASH acknowledgement without pending transmission");
        }
        Ok(())
    }
    /// One NAK per reject condition: further damaged or out-of-sequence frames are dropped
    /// silently until an in-sequence frame arrives.
    async fn refuse<W: AsyncWrite + Unpin>(&mut self, writer: &mut W) -> Result<()> {
        if !self.reject {
            self.reject = true;
            control_write(writer, 0xa0 | self.received).await?;
        }
        Ok(())
    }
    async fn transmit<W: AsyncWrite + Unpin>(
        &mut self,
        request: Request,
        writer: &mut W,
    ) -> Result<()> {
        if request.reply.is_closed() {
            return Ok(());
        }
        if Instant::now() >= request.deadline {
            let _ = request
                .reply
                .send(Err(anyhow::anyhow!("ASH send expired before transmission")));
            return Ok(());
        }
        let frame = Frame {
            control: (self.sent << 4) | self.received,
            data: request.data.to_vec(),
        };
        let until = Instant::now() + IN_FLIGHT;
        tokio::time::timeout_at(until, wire::write(writer, &frame)).await??;
        let now = Instant::now();
        self.pending = Some(Pending {
            request,
            number: self.sent,
            first: Some(now),
            timeouts: 0,
            retry: now + self.timer.period,
            until,
        });
        Ok(())
    }
    async fn timeout<W: AsyncWrite + Unpin>(&mut self, writer: &mut W) -> Result<()> {
        let Some(p) = self.pending.as_mut() else {
            return Ok(());
        };
        if Instant::now() >= p.until {
            bail!("ASH DATA frame unacknowledged for {IN_FLIGHT:?}");
        }
        if p.timeouts >= MAX_TIMEOUTS {
            bail!("ASH acknowledgement timeouts exceeded");
        }
        p.timeouts += 1;
        p.first = None;
        self.timer.timed_out();
        resend(p, self.received, writer).await?;
        p.retry = Instant::now() + self.timer.period;
        Ok(())
    }
}
/// Send the pending DATA frame again with the retransmission bit and the current
/// acknowledgement number.
async fn resend<W: AsyncWrite + Unpin>(p: &Pending, received: u8, writer: &mut W) -> Result<()> {
    let frame = Frame {
        control: (p.number << 4) | 0x08 | received,
        data: p.request.data.to_vec(),
    };
    tokio::time::timeout_at(p.until, wire::write(writer, &frame)).await??;
    Ok(())
}
impl Link {
    pub async fn open<T: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
        stream: T,
    ) -> Result<Self> {
        Self::open_counted(stream, Arc::default()).await
    }
    /// Open the link, counting what the NCP does that the link survives in `counters`.
    pub async fn open_counted<T: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
        stream: T,
        counters: Arc<Counters>,
    ) -> Result<Self> {
        // Only an explicitly selected EZSP transport reaches this initialization. The
        // transport is split first and only its read half is buffered, so reading a buffered
        // byte takes no lock shared with the writer; reads go through the buffer from the
        // reset on, so bytes read ahead during the handshake stay with the link.
        let (reader, mut writer) = tokio::io::split(stream);
        let mut reader = tokio::io::BufReader::with_capacity(READ_BUFFER, reader);
        let deadline = Instant::now() + Duration::from_secs(5);
        // A cancel byte discards whatever the NCP has received so far, then RST, in one write.
        let rst = wire::Control::new(0xc0)?;
        let mut reset = [0x1a; 5];
        reset[1..].copy_from_slice(rst.as_bytes());
        // A failed NCP reports ERROR until an RST resets it (UG101), and one waits in its queue
        // ahead of the RSTACK of the RST just sent, so the RSTACK is still awaited; the error
        // names the failure when none comes.
        let mut failed = None;
        let handshake = tokio::time::timeout_at(deadline, async {
            loop {
                writer.write_all(&reset).await?;
                writer.flush().await?;
                let again = Instant::now() + RSTACK_WAIT;
                while let Ok(frame) = tokio::time::timeout_at(again, wire::read(&mut reader)).await
                {
                    let Some(frame) = frame? else {
                        continue;
                    };
                    if frame.control == 0xc1 {
                        if frame.data[0] != 2 {
                            bail!("unsupported ASH version {:#04x}", frame.data[0]);
                        }
                        tracing::debug!(reset = %Code(frame.data[1]), "NCP reset");
                        return Ok(());
                    }
                    if frame.control == 0xc2 {
                        tracing::debug!(error = %Code(frame.data[1]), "NCP reported an ASH error before its reset");
                        failed = Some(frame.data[1]);
                    }
                }
                tracing::debug!("ASH reset unanswered; sending it again");
            }
        })
        .await;
        match (handshake, failed) {
            (Ok(result), _) => result?,
            (Err(_), Some(code)) => bail!(
                "NCP failed during ASH initialization with {} and did not answer its reset",
                Code(code)
            ),
            (Err(_), None) => bail!("ASH initialization deadline elapsed"),
        }
        let (tx, mut incoming) = mpsc::channel::<Result<Option<Frame>>>(64);
        let reader = Reader(crate::logging::spawn(async move {
            loop {
                let frame = wire::read(&mut reader).await;
                let failed = frame.is_err();
                if tx.send(frame).await.is_err() || failed {
                    break;
                }
            }
        }));
        let (requests, mut rx) = mpsc::channel::<Request>(32);
        let (frames, _) = broadcast::channel(64);
        let bus = frames.clone();
        let (live, alive) = watch::channel(true);
        let stop = Arc::new(tokio::sync::Notify::new());
        let stopping = stop.clone();
        let mut owner = Owner {
            pending: None,
            sent: 0,
            received: 0,
            damaged: 0,
            reject: false,
            heard: false,
            restarted: false,
            timer: AckTimer::new(),
            counters: counters.clone(),
        };
        crate::logging::spawn(async move {
            let mut _reader = reader;
            let result: Result<()> = async {
                loop {
                    tokio::select! {
                        _ = stopping.notified() => break,
                        frame = incoming.recv() => {
                            let Some(frame) = frame else { break };
                            owner.receive(frame?, &mut writer, &bus).await?;
                        }
                        request = rx.recv(), if owner.pending.is_none() => {
                            let Some(request) = request else { break };
                            owner.transmit(request, &mut writer).await?;
                        }
                        _ = async {
                            match &owner.pending {
                                Some(p) => tokio::time::sleep_until(p.retry.min(p.until)).await,
                                None => std::future::pending::<()>().await,
                            }
                        } => owner.timeout(&mut writer).await?,
                    }
                }
                Ok(())
            }
            .await;
            if let Err(error) = &result {
                tracing::warn!(error = %format!("{error:#}"), "ASH link failed");
            }
            // Release both split transport halves (and their coordinator lease) before reporting closure.
            _reader.0.abort();
            let _ = (&mut _reader.0).await;
            drop(writer);
            let _ = live.send(false);
            if let Some(p) = owner.pending {
                let _ = p.request.reply.send(Err(result
                    .err()
                    .unwrap_or_else(|| anyhow::anyhow!("ASH link closed"))));
            }
        });
        Ok(Self {
            requests,
            frames,
            alive,
            stop,
            counters,
        })
    }
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<Zeroizing<Vec<u8>>>> {
        self.frames.subscribe()
    }
    pub fn health(&self) -> watch::Receiver<bool> {
        self.alive.clone()
    }
    /// What the NCP did that this link (and the earlier links sharing its counters) survived.
    pub fn counters(&self) -> &Counters {
        &self.counters
    }
    pub fn close(&self) {
        self.stop.notify_one();
    }
    pub async fn close_wait(&self, deadline: Instant) -> Result<()> {
        self.close();
        let mut health = self.health();
        tokio::time::timeout_at(deadline, async {
            while *health.borrow() {
                if health.changed().await.is_err() {
                    break;
                }
            }
        })
        .await
        .context("ASH transport close deadline elapsed")?;
        Ok(())
    }
    /// Send one DATA frame. It must go out before `deadline`; once sent, UG101's
    /// retransmissions run their course: the frame is acknowledged, or the link fails at the
    /// fifth acknowledgement timeout, at most `IN_FLIGHT` after it was sent.
    pub async fn send(&self, data: Vec<u8>, deadline: Instant) -> Result<()> {
        let data = Zeroizing::new(data);
        if !*self.alive.borrow() {
            bail!("ASH link closed");
        }
        if !(3..=wire::MAX_DATA).contains(&data.len()) {
            bail!("invalid ASH data length");
        }
        let (reply, rx) = oneshot::channel();
        self.requests
            .try_send(Request {
                data,
                deadline,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("ASH send queue unavailable"))?;
        tokio::time::timeout_at(deadline + IN_FLIGHT, rx)
            .await
            .context("ASH send deadline elapsed")?
            .context("ASH owner stopped")?
    }
}

async fn control_write<T: AsyncWrite + Unpin>(writer: &mut T, control: u8) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(5), wire::write_control(writer, control))
        .await
        .context("ASH control write deadline elapsed")?
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, DuplexStream};
    /// A scripted NCP on the far end of an in-memory serial line.
    struct Ncp(DuplexStream);
    impl Ncp {
        /// The next whole frame the host sent.
        async fn frame(&mut self) -> Frame {
            let next = async {
                loop {
                    if let Some(frame) = wire::read(&mut self.0).await.unwrap() {
                        return frame;
                    }
                }
            };
            tokio::time::timeout(Duration::from_secs(8), next)
                .await
                .expect("the host sent no frame")
        }
        async fn send(&mut self, control: u8, data: &[u8]) {
            let frame = Frame {
                control,
                data: data.to_vec(),
            };
            wire::write(&mut self.0, &frame).await.unwrap();
        }
        async fn raw(&mut self, bytes: &[u8]) {
            self.0.write_all(bytes).await.unwrap();
        }
        /// Whether the host sends nothing for `wait`.
        async fn silent(&mut self, wait: Duration) -> bool {
            let mut byte = [0];
            tokio::time::timeout(wait, self.0.read_exact(&mut byte))
                .await
                .is_err()
        }
    }
    fn line() -> (DuplexStream, Ncp) {
        let (host, ncp) = tokio::io::duplex(4096);
        (host, Ncp(ncp))
    }
    async fn open() -> (Link, Ncp) {
        let (host, mut ncp) = line();
        let opening = tokio::spawn(Link::open(host));
        assert_eq!(ncp.frame().await.control, 0xc0);
        ncp.send(0xc1, &[2, 0x02]).await;
        let Ok(link) = opening.await.unwrap() else {
            panic!("the link did not open");
        };
        (link, ncp)
    }
    fn send(link: &Link, data: &[u8]) -> tokio::task::JoinHandle<Result<()>> {
        let (link, data) = (link.clone(), data.to_vec());
        tokio::spawn(async move {
            link.send(data, Instant::now() + Duration::from_secs(5))
                .await
        })
    }
    async fn closed(link: &Link) {
        let mut health = link.health();
        tokio::time::timeout(Duration::from_secs(2), async {
            while *health.borrow() {
                health.changed().await.unwrap();
            }
        })
        .await
        .expect("the link stayed open");
    }
    fn ack(frame: &Frame) -> u8 {
        0x80 | (((frame.control >> 4) + 1) & 7)
    }
    #[tokio::test]
    async fn not_ready_acknowledgements_keep_the_link_and_are_counted() {
        let (link, mut ncp) = open().await;
        let sending = send(&link, &[1, 2, 3]);
        let first = ncp.frame().await;
        assert_eq!(
            (first.control, first.data.as_slice()),
            (0x00, &[1, 2, 3][..])
        );
        // A NAK with nRdy: the frame comes again with the retransmission bit.
        ncp.send(0xa8, &[]).await;
        let again = ncp.frame().await;
        assert_eq!(
            (again.control, again.data.as_slice()),
            (0x08, &[1, 2, 3][..])
        );
        // An ACK with nRdy acknowledges it.
        ncp.send(0x89, &[]).await;
        sending.await.unwrap().unwrap();
        assert!(*link.health().borrow());
        assert_eq!(link.counters().not_ready(), 2);
        assert_eq!(link.counters().reserved(), 0);
    }
    /// ACK 1 (0x91) and NAK 0 (0xB0) with the reserved bit 4 set and an intact CRC.
    const RESERVED_ACK: [u8; 4] = [0x91, 0x72, 0x68, 0x7e];
    const RESERVED_NAK: [u8; 4] = [0xb0, 0x46, 0x2b, 0x7e];
    /// A control byte with the reserved bit is discarded like an invalid frame: one NAK for
    /// the reject condition, counted, and never the end of the link, however many arrive.
    #[tokio::test]
    async fn reserved_control_bits_are_naked_and_counted_without_ending_the_link() {
        let (link, mut ncp) = open().await;
        let sending = send(&link, &[1, 2, 3]);
        assert_eq!(ncp.frame().await.control, 0x00);
        // It does not acknowledge the pending frame, even though its number would.
        ncp.raw(&RESERVED_ACK).await;
        assert_eq!(ncp.frame().await.control, 0xa0);
        for _ in 0..2 * DAMAGED_FRAMES {
            ncp.raw(&RESERVED_ACK).await;
            ncp.raw(&RESERVED_NAK).await;
        }
        // Still within one reject condition: no further NAK, and no retransmission either.
        assert!(ncp.silent(Duration::from_millis(300)).await);
        assert_eq!(
            link.counters().reserved(),
            1 + 4 * u64::from(DAMAGED_FRAMES)
        );
        ncp.send(0x81, &[]).await;
        sending.await.unwrap().unwrap();
        assert!(*link.health().borrow());
        // The link carries the next frame as usual.
        let sending = send(&link, &[4, 5, 6]);
        let next = ncp.frame().await;
        assert_eq!((next.control, next.data.as_slice()), (0x10, &[4, 5, 6][..]));
        ncp.send(ack(&next), &[]).await;
        sending.await.unwrap().unwrap();
        assert_eq!(link.counters().not_ready(), 0);
    }
    #[tokio::test]
    async fn naks_resend_at_once_without_using_the_timeout_budget() {
        let (link, mut ncp) = open().await;
        let sending = send(&link, &[1, 2, 3]);
        assert_eq!(ncp.frame().await.control, 0x00);
        let began = Instant::now();
        // More NAKs than the link allows timeouts, each answered at once.
        for _ in 0..2 * MAX_TIMEOUTS {
            ncp.send(0xa0, &[]).await;
            assert_eq!(ncp.frame().await.control, 0x08);
        }
        assert!(began.elapsed() < ACK_INITIAL, "{:?}", began.elapsed());
        ncp.send(0x81, &[]).await;
        sending.await.unwrap().unwrap();
        assert!(*link.health().borrow());
    }
    /// UG101's budget through `Link::send` against an NCP that never acknowledges: the frame
    /// goes out again after t_rx_ack (1.6 s), and after each doubled wait (3.2 s), four times
    /// in all, keeping its number and data with the current acknowledgement number; the fifth
    /// timeout fails the send and the link, 14.4 s after the first transmission. The send's
    /// 5 s deadline bounds only when the frame may start.
    #[tokio::test]
    async fn a_send_takes_four_acknowledgement_timeouts_and_the_fifth_fails_the_link() {
        let (link, mut ncp) = open().await;
        // A frame from the NCP first, so retransmissions carry acknowledgement number 1.
        ncp.send(0x00, &[9, 9, 9]).await;
        assert_eq!(ncp.frame().await.control, 0x81);
        let sending = send(&link, &[1, 2, 3]);
        let first = ncp.frame().await;
        let sent = Instant::now();
        assert_eq!(
            (first.control, first.data.as_slice()),
            (0x01, &[1, 2, 3][..])
        );
        for expected in [1600, 4800, 8000, 11200] {
            let again = ncp.frame().await;
            let at = sent.elapsed();
            assert_eq!(
                (again.control, again.data.as_slice()),
                (0x09, &[1, 2, 3][..])
            );
            assert!(
                (Duration::from_millis(expected - 50)..Duration::from_millis(expected + 600))
                    .contains(&at),
                "retransmission expected at {expected} ms, came at {at:?}"
            );
        }
        let error = sending.await.unwrap().unwrap_err();
        let failed = sent.elapsed();
        assert!(
            (Duration::from_millis(14350)..Duration::from_millis(15200)).contains(&failed),
            "{failed:?}"
        );
        assert!(
            format!("{error:#}").contains("timeouts exceeded"),
            "{error:#}"
        );
        closed(&link).await;
    }
    #[tokio::test]
    async fn quick_acknowledgements_shorten_t_rx_ack_to_its_minimum() {
        let (link, mut ncp) = open().await;
        for i in 0..24 {
            let sending = send(&link, &[i, 0, 0]);
            let frame = ncp.frame().await;
            ncp.send(ack(&frame), &[]).await;
            sending.await.unwrap().unwrap();
        }
        let sending = send(&link, &[1, 2, 3]);
        let frame = ncp.frame().await;
        let sent = Instant::now();
        let again = ncp.frame().await;
        let waited = sent.elapsed();
        assert_eq!(again.control, frame.control | 0x08);
        assert!(
            (Duration::from_millis(380)..Duration::from_millis(750)).contains(&waited),
            "{waited:?}"
        );
        ncp.send(ack(&frame), &[]).await;
        sending.await.unwrap().unwrap();
    }
    #[test]
    fn t_rx_ack_averages_first_transmissions_within_its_bounds() {
        let mut timer = AckTimer::new();
        assert_eq!(timer.period, Duration::from_millis(1600));
        timer.acknowledged(Duration::from_millis(2000));
        assert_eq!(timer.period, Duration::from_millis(2400));
        timer.acknowledged(Duration::from_secs(10));
        assert_eq!(timer.period, ACK_MAX);
        for _ in 0..32 {
            timer.acknowledged(Duration::ZERO);
        }
        assert_eq!(timer.period, ACK_MIN);
        timer.timed_out();
        assert_eq!(timer.period, Duration::from_millis(800));
        timer.timed_out();
        timer.timed_out();
        timer.timed_out();
        assert_eq!(timer.period, ACK_MAX);
    }
    #[tokio::test]
    async fn the_reject_condition_sends_one_nak_until_an_in_sequence_frame_arrives() {
        let (link, mut ncp) = open().await;
        let mut frames = link.subscribe();
        let damaged = [0x00, 0x01, 0x02, 0x03, 0x04, 0x7e];
        ncp.raw(&damaged).await;
        assert_eq!(ncp.frame().await.control, 0xa0);
        // Another damaged frame and an out-of-sequence first transmission: no second NAK.
        ncp.raw(&damaged).await;
        ncp.send(0x20, &[9, 9, 9]).await;
        assert!(ncp.silent(Duration::from_millis(300)).await);
        // The expected frame: delivered and acknowledged; the reject condition ends.
        ncp.send(0x00, &[1, 2, 3]).await;
        assert_eq!(ncp.frame().await.control, 0x81);
        assert_eq!(**frames.recv().await.unwrap(), [1, 2, 3]);
        // The previous frame again, retransmitted: acknowledged again, delivered once.
        ncp.send(0x08, &[1, 2, 3]).await;
        assert_eq!(ncp.frame().await.control, 0x81);
        // A retransmission of a frame the host never received is refused.
        ncp.send(0x58, &[7, 7, 7]).await;
        assert_eq!(ncp.frame().await.control, 0xa1);
        assert!(frames.try_recv().is_err());
        assert!(*link.health().borrow());
    }
    #[tokio::test]
    async fn an_unanswered_reset_is_sent_again_after_t_rstack() {
        let (host, mut ncp) = line();
        let opening = tokio::spawn(Link::open(host));
        let mut first = [0; 5];
        ncp.0.read_exact(&mut first).await.unwrap();
        assert_eq!(first, [0x1a, 0xc0, 0x38, 0xbc, 0x7e]);
        let began = Instant::now();
        assert_eq!(ncp.frame().await.control, 0xc0);
        let waited = began.elapsed();
        assert!(waited >= Duration::from_millis(3150), "{waited:?}");
        // RSTACK followed at once by a DATA frame: read ahead with the RSTACK, it is kept.
        let mut bytes = Frame {
            control: 0xc1,
            data: vec![2, 0x0b],
        }
        .encode()
        .unwrap();
        bytes.extend(
            Frame {
                control: 0x00,
                data: vec![1, 2, 3],
            }
            .encode()
            .unwrap(),
        );
        ncp.raw(&bytes).await;
        let Ok(link) = opening.await.unwrap() else {
            panic!("the link did not open");
        };
        assert_eq!(ncp.frame().await.control, 0x81);
        assert!(*link.health().borrow());
    }
    /// The read buffer sits on the read half from the reset on: two DATA frames that arrive in
    /// the same write as the RSTACK, read ahead with it, are received in order and
    /// acknowledged, and nothing of them is read twice.
    #[tokio::test]
    async fn frames_read_ahead_with_the_rstack_stay_with_the_link() {
        let (host, mut ncp) = line();
        let opening = tokio::spawn(Link::open(host));
        assert_eq!(ncp.frame().await.control, 0xc0);
        let mut bytes = vec![];
        for (control, data) in [
            (0xc1, vec![2, 0x0b]),
            (0x00, vec![1, 2, 3]),
            (0x10, vec![4, 5, 6]),
        ] {
            bytes.extend(Frame { control, data }.encode().unwrap());
        }
        ncp.raw(&bytes).await;
        let Ok(link) = opening.await.unwrap() else {
            panic!("the link did not open");
        };
        assert_eq!(ncp.frame().await.control, 0x81);
        assert_eq!(ncp.frame().await.control, 0x82);
        assert!(ncp.silent(Duration::from_millis(300)).await);
        // The link goes on from there: its next DATA frame acknowledges both.
        let sending = send(&link, &[7, 8, 9]);
        let next = ncp.frame().await;
        assert_eq!((next.control, next.data.as_slice()), (0x02, &[7, 8, 9][..]));
        ncp.send(ack(&next), &[]).await;
        sending.await.unwrap().unwrap();
        assert!(*link.health().borrow());
    }
    /// What an SLZB-07 (EmberZNet 7.4.1, hardware flow control) did after a session whose RTS
    /// line was inactive: the handshake gets the RSTACK it queued then, and the RSTACK of the
    /// link's own reset follows the first DATA frame, which it dropped. The frame goes again at
    /// once and the link stays; a second software reset ends it.
    #[tokio::test]
    async fn a_queued_reset_acknowledgement_does_not_end_the_link() {
        let (link, mut ncp) = open().await;
        let sending = send(&link, &[1, 2, 3]);
        assert_eq!(ncp.frame().await.control, 0x00);
        let reset = Instant::now();
        ncp.send(0xc1, &[2, SOFTWARE_RESET]).await;
        let again = ncp.frame().await;
        assert!(
            reset.elapsed() < ACK_INITIAL,
            "sent again only after a timeout"
        );
        assert_eq!(
            (again.control, again.data.as_slice()),
            (0x08, &[1, 2, 3][..])
        );
        ncp.send(ack(&again), &[]).await;
        sending.await.unwrap().unwrap();
        assert!(*link.health().borrow());
        let sending = send(&link, &[4, 5, 6]);
        assert_eq!(ncp.frame().await.control, 0x10);
        ncp.send(0xc1, &[2, SOFTWARE_RESET]).await;
        let error = sending.await.unwrap().unwrap_err();
        assert!(format!("{error:#}").contains("0x0b"), "{error:#}");
        closed(&link).await;
    }
    /// What the SLZB-07 sent after a session that held its RTS input inactive: an ERROR frame
    /// from its failed state, then the RSTACK of the RST. The link opens.
    #[tokio::test]
    async fn an_error_queued_ahead_of_the_reset_acknowledgement_opens_the_link() {
        let (host, mut ncp) = line();
        let opening = tokio::spawn(Link::open(host));
        assert_eq!(ncp.frame().await.control, 0xc0);
        ncp.send(0xc2, &[2, 0x03]).await;
        ncp.send(0xc1, &[2, SOFTWARE_RESET]).await;
        let Ok(link) = opening.await.unwrap() else {
            panic!("the link did not open");
        };
        let sending = send(&link, &[1, 2, 3]);
        let first = ncp.frame().await;
        assert_eq!(first.control, 0x00);
        ncp.send(ack(&first), &[]).await;
        sending.await.unwrap().unwrap();
    }
    #[tokio::test]
    async fn reset_and_error_codes_name_the_failure() {
        let (host, mut ncp) = line();
        let opening = tokio::spawn(Link::open(host));
        assert_eq!(ncp.frame().await.control, 0xc0);
        ncp.send(0xc2, &[2, 0x51]).await;
        let Err(error) = opening.await.unwrap() else {
            panic!("an NCP error opened the link");
        };
        assert!(format!("{error:#}").contains("0x51"), "{error:#}");
        let (link, mut ncp) = open().await;
        let sending = send(&link, &[1, 2, 3]);
        assert_eq!(ncp.frame().await.control, 0x00);
        ncp.send(0xc1, &[2, 0x03]).await;
        let error = sending.await.unwrap().unwrap_err();
        assert!(format!("{error:#}").contains("0x03"), "{error:#}");
        closed(&link).await;
    }
}
