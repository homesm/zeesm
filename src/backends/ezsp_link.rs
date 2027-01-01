//! Serialized EZSP commands, independent of ASH link acknowledgements.
use super::ash_link;
use age::secrecy::zeroize::{Zeroize, Zeroizing};
use anyhow::{Context, Result, bail};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{broadcast, mpsc, oneshot, watch},
    time::Instant,
};
pub struct Frame {
    pub id: u16,
    pub data: Vec<u8>,
}
impl Drop for Frame {
    fn drop(&mut self) {
        self.data.zeroize();
    }
}
impl std::fmt::Debug for Frame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Frame")
            .field("id", &self.id)
            .field("length", &self.data.len())
            .finish()
    }
}
/// The EzspStatus an invalidCommand response gives as its reason.
struct Reason(Option<u8>);
impl std::fmt::Display for Reason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Some(status) => write!(f, "EzspStatus {status:#04x}"),
            None => f.write_str("no EzspStatus"),
        }
    }
}
#[derive(Debug)]
pub(crate) struct BackgroundBusy;
impl std::fmt::Display for BackgroundBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("foreground coordinator work has priority")
    }
}
impl std::error::Error for BackgroundBusy {}
/// The NCP answered version negotiation with a protocol or stack type this host does not use.
#[derive(Debug)]
pub(crate) struct UnsupportedVersion {
    pub protocol: u8,
    pub stack_version: u16,
}
impl std::fmt::Display for UnsupportedVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("unsupported EZSP version or stack type")
    }
}
impl std::error::Error for UnsupportedVersion {}
struct Request {
    background: bool,
    id: u16,
    data: Zeroizing<Vec<u8>>,
    legacy: bool,
    /// Transmission deadline: at most 5 seconds after the request was made.
    deadline: Instant,
    /// The caller's deadline. Once ASH has the request acknowledged, it fails after
    /// `SILENCE` without any frame from the NCP; callbacks queued ahead of its response keep
    /// it waiting until this limit, but never less than `SILENCE` after the acknowledgement.
    limit: Instant,
    reply: oneshot::Sender<Result<Zeroizing<Vec<u8>>>>,
}
/// How long a sent request waits for its response without any frame from the NCP, counted
/// from ASH's acknowledgement of the request, so ASH's own retransmissions never use it up.
const SILENCE: Duration = Duration::from_secs(5);
struct Pending {
    request: Request,
    sequence: u8,
}
#[derive(Clone)]
pub struct Link {
    requests: mpsc::Sender<Request>,
    frames: broadcast::Sender<Arc<Frame>>,
    alive: watch::Receiver<bool>,
    /// Frames the NCP marked with the overflow bit since the link opened.
    overflows: watch::Receiver<u64>,
    ash: ash_link::Link,
    pub version: u8,
    pub stack_version: u16,
}
impl Link {
    pub async fn open<T: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
        stream: T,
    ) -> Result<Self> {
        Self::open_counted(stream, Arc::default()).await
    }
    /// Open the link, counting what the NCP does that the ASH link survives in `counters`.
    pub async fn open_counted<T: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
        stream: T,
        counters: Arc<ash_link::Counters>,
    ) -> Result<Self> {
        let ash = ash_link::Link::open_counted(stream, counters).await?;
        let mut incoming = ash.subscribe();
        let mut health = ash.health();
        let (requests, mut rx) = mpsc::channel::<Request>(32);
        let (frames, _) = broadcast::channel(64);
        let bus = frames.clone();
        let (live, alive) = watch::channel(true);
        let (overflow, overflows) = watch::channel(0u64);
        let owner = ash.clone();
        crate::logging::spawn(async move {
            let mut pending = None::<Pending>;
            let mut waiting = None::<Request>;
            let mut next = 0usize;
            let mut reusable = [Instant::now(); 256];
            // Silence bound for the pending response, renewed by every frame from the NCP.
            let mut quiet = Instant::now();
            // The earliest the pending response fails: `SILENCE` after ASH acknowledged it.
            let mut floor = Instant::now();
            let result:Result<()>=async {loop {if !*health.borrow(){bail!("ASH link closed");}tokio::select!{
                _=health.changed()=>{if !*health.borrow(){bail!("ASH link closed");}},
                data=incoming.recv()=>{
                    let data=data.context("EZSP callback stream unavailable")?;
                    if pending.is_some(){quiet=Instant::now()+SILENCE;}
                    let Some(&control)=data.get(1).filter(|_|data.len()>=3) else{bail!("truncated EZSP frame");};
                    // A response (bit 7) for network 0 (bits 6-5) that fit the NCP's buffer
                    // (bit 1, truncated); callback type 3 (bits 4-3) is reserved.
                    if control&0x80==0||control&0x62!=0||control&0x18==0x18{bail!("invalid or truncated EZSP frame control {control:#04x}");}
                    // Overflow (bit 0): the NCP ran out of buffers and dropped input since its
                    // previous response. This frame is intact; the loss is counted and reported.
                    if control&0x01!=0{overflow.send_modify(|count|*count+=1);tracing::warn!(overflows=*overflow.borrow(),"EZSP NCP dropped input for lack of buffers");}
                    let legacy=pending.as_ref().is_some_and(|p|p.request.legacy)&&data[2]==0;
                    let (id,body)=if legacy{(data[2] as u16,&data[3..])}else{if data.len()<5||data[2]!=1{bail!("unsupported EZSP extended header");}(u16::from_le_bytes([data[3],data[4]]),&data[5..])};
                    if control&0x18!=0{let _=bus.send(Arc::new(Frame{id,data:body.to_vec()}));continue;}
                    // invalidCommand names its reason (an EzspStatus) in its first byte. One
                    // command is in flight at a time, so while one is pending it can only answer
                    // that command, whatever its sequence byte: the command fails at once with the
                    // reason and the link stays up (a frame ID this firmware lacks is the caller's
                    // error, not a broken link).
                    if id==0x58{
                        let reason=Reason(body.first().copied());
                        match pending.take(){
                            Some(p)=>{
                                reusable[p.sequence as usize]=Instant::now()+Duration::from_secs(5);
                                if data[0]!=p.sequence{tracing::warn!(sequence=data[0],expected=p.sequence,%reason,"NCP rejected the pending EZSP command under another sequence");}
                                let _=p.request.reply.send(Err(anyhow::anyhow!("NCP rejected EZSP command {:04x} with {reason}",p.request.id)));
                            }
                            None=>tracing::warn!(sequence=data[0],%reason,"NCP rejected an EZSP frame that matches no request"),
                        }
                        continue;
                    }
                    let Some(p)=pending.as_ref().filter(|p|data[0]==p.sequence) else{continue;};
                    if id!=p.request.id{bail!("EZSP command response identifier mismatch");}
                    let p=pending.take().unwrap();reusable[p.sequence as usize]=Instant::now()+Duration::from_secs(5);let _=p.request.reply.send(Ok(Zeroizing::new(body.to_vec())));
                },
                // Read on while a response is outstanding: a new request waits in `waiting`,
                // and once every holder of the link is gone (a start that ran out of time drops
                // its worker) `recv` ends at once and the coordinator session is released.
                request=rx.recv(),if waiting.is_none()=>{
                    let Some(request)=request else{break;};if request.reply.is_closed(){continue;}
                    waiting=Some(request);
                },
                // Every sequence answered within 5 s: hold the request until the oldest
                // becomes reusable (back-pressure) instead of failing it.
                _=tokio::time::sleep_until(*reusable.iter().min().unwrap()),if pending.is_none()&&waiting.is_some()=>{},
                _=async{if let Some(p)=&pending{tokio::time::sleep_until(p.request.limit.max(floor).min(quiet)).await}else{std::future::pending::<()>().await}}=>{bail!("EZSP response deadline elapsed");}
            }
            if pending.is_none() && let Some(request)=waiting.take() {
                    if request.reply.is_closed(){continue;}
                    if Instant::now()>=request.deadline{let _=request.reply.send(Err(anyhow::anyhow!("EZSP request expired before transmission")));continue;}
                    let now=Instant::now();
                    if request.background && reusable.iter().filter(|at|**at<=now).count()<=32 {let _=request.reply.send(Err(BackgroundBusy.into()));continue;}
                    let Some(id)=(0..256).map(|i|(next+i)%256).find(|i|reusable[*i]<=Instant::now())else{waiting=Some(request);continue;};next=(id+1)%256;
                    let mut bytes=if request.legacy{vec![id as u8,0,request.id as u8]}else{vec![id as u8,0,1,request.id as u8,(request.id>>8)as u8]};bytes.extend(request.data.iter());
                    // ASH runs its own retransmissions (at most 16 s once sent); the silence
                    // window starts when it has the request acknowledged.
                    let deadline=request.deadline;pending=Some(Pending{request,sequence:id as u8});owner.send(bytes,deadline).await?;quiet=Instant::now()+SILENCE;floor=quiet;
            }}Ok(())}.await;
            owner.close();
            let _ = live.send(false);
            if let Some(request) = waiting {
                let _ = request.reply.send(Err(anyhow::anyhow!("EZSP link closed")));
            }
            if let Some(p) = pending {
                let _ = p.request.reply.send(Err(result
                    .err()
                    .unwrap_or_else(|| anyhow::anyhow!("EZSP link closed"))));
            }
        });
        let mut link = Self {
            requests,
            frames,
            alive,
            overflows,
            ash,
            version: 0,
            stack_version: 0,
        };
        let version = link
            .exchange(0, vec![19], true, super::aps::deadline())
            .await?;
        if version.len() != 4 {
            link.close();
            bail!("invalid EZSP version response");
        }
        if version[1] != 2 || ![13, 14, 16, 17, 18, 19].contains(&version[0]) {
            link.close();
            return Err(UnsupportedVersion {
                protocol: version[0],
                stack_version: u16::from_le_bytes([version[2], version[3]]),
            }
            .into());
        }
        link.version = version[0];
        link.stack_version = u16::from_le_bytes([version[2], version[3]]);
        if link.version != 19
            && link
                .request(0, vec![link.version], super::aps::deadline())
                .await?
                .as_slice()
                != version.as_slice()
        {
            link.close();
            bail!("EZSP version negotiation changed stack identity");
        }
        Ok(link)
    }
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<Frame>> {
        self.frames.subscribe()
    }
    pub fn health(&self) -> watch::Receiver<bool> {
        self.alive.clone()
    }
    /// Counts the frames that said the NCP dropped input (the overflow bit); it changes with
    /// each one.
    pub fn overflows(&self) -> watch::Receiver<u64> {
        self.overflows.clone()
    }
    /// What the NCP did that the ASH link survived (nRdy, reserved control bits).
    pub fn counters(&self) -> &ash_link::Counters {
        self.ash.counters()
    }
    pub fn close(&self) {
        self.ash.close();
    }
    pub async fn close_wait(&self, deadline: Instant) -> Result<()> {
        self.ash.close_wait(deadline).await
    }
    pub async fn request(&self, id: u16, data: Vec<u8>, deadline: Instant) -> Result<Vec<u8>> {
        let mut response = self.secret_request(id, data, deadline).await?;
        Ok(std::mem::take(&mut *response))
    }
    pub async fn secret_request(
        &self,
        id: u16,
        data: Vec<u8>,
        deadline: Instant,
    ) -> Result<Zeroizing<Vec<u8>>> {
        self.exchange(id, data, false, deadline).await
    }
    pub(crate) async fn background_secret_request(
        &self,
        id: u16,
        data: Vec<u8>,
        deadline: Instant,
    ) -> Result<Zeroizing<Vec<u8>>> {
        let data = Zeroizing::new(data);
        if !*self.alive.borrow() {
            bail!("EZSP link closed");
        }
        if self.requests.capacity() <= 8 {
            return Err(BackgroundBusy.into());
        }
        if data.len() > 215 {
            bail!("EZSP payload budget exceeded");
        }
        let limit = deadline;
        let deadline = deadline.min(Instant::now() + Duration::from_secs(5));
        let (reply, rx) = oneshot::channel();
        self.requests
            .try_send(Request {
                id,
                data,
                legacy: false,
                background: true,
                deadline,
                limit,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("EZSP request queue unavailable"))?;
        tokio::time::timeout_at(limit, rx)
            .await
            .context("EZSP snapshot request expired")?
            .context("EZSP owner stopped")?
    }
    async fn exchange(
        &self,
        id: u16,
        data: Vec<u8>,
        legacy: bool,
        deadline: Instant,
    ) -> Result<Zeroizing<Vec<u8>>> {
        let data = Zeroizing::new(data);
        if !*self.alive.borrow() {
            bail!("EZSP link closed");
        }
        if data.len() > 215 {
            bail!("EZSP payload budget exceeded");
        }
        let limit = deadline;
        let deadline = deadline.min(Instant::now() + Duration::from_secs(5));
        let (reply, rx) = oneshot::channel();
        self.requests
            .try_send(Request {
                id,
                data,
                legacy,
                background: false,
                deadline,
                limit,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("EZSP request queue unavailable"))?;
        tokio::time::timeout_at(limit, rx)
            .await
            .context("EZSP request deadline elapsed")?
            .context("EZSP owner stopped")?
    }
    pub fn status(&self, data: &mut &[u8]) -> Result<u32> {
        let len = if self.version == 13 { 1 } else { 4 };
        let bytes = data.get(..len).context("truncated EZSP status")?;
        let value = if len == 1 {
            bytes[0] as u32
        } else {
            u32::from_le_bytes(bytes.try_into()?)
        };
        *data = &data[len..];
        Ok(value)
    }
    pub async fn successful(
        &self,
        id: u16,
        parameters: Vec<u8>,
        deadline: Instant,
    ) -> Result<Vec<u8>> {
        let response = self.request(id, parameters, deadline).await?;
        let mut data = response.as_slice();
        let status = self.status(&mut data)?;
        if status != 0 {
            bail!("EZSP command {id:04x} failed with status {status:08x}");
        }
        Ok(data.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::super::ash_wire::{self as wire, Frame as AshFrame};
    use super::*;
    use tokio::io::DuplexStream;
    /// A scripted EZSP 19 NCP on the far end of an in-memory serial line, speaking ASH.
    struct Ncp {
        line: DuplexStream,
        sent: u8,
        received: u8,
    }
    impl Ncp {
        /// The next DATA frame the host sent; its ACKs are skipped.
        async fn data(&mut self) -> AshFrame {
            let next = async {
                loop {
                    if let Some(frame) = wire::read(&mut self.line).await.unwrap()
                        && frame.control < 0x80
                    {
                        return frame;
                    }
                }
            };
            tokio::time::timeout(Duration::from_secs(8), next)
                .await
                .expect("the host sent no DATA frame")
        }
        async fn ack(&mut self, frame: &AshFrame) {
            self.received = ((frame.control >> 4) + 1) & 7;
            wire::write_control(&mut self.line, 0x80 | self.received)
                .await
                .unwrap();
        }
        /// An EZSP frame from the NCP in its next DATA frame.
        async fn send(&mut self, ezsp: Vec<u8>) {
            let control = (self.sent << 4) | self.received;
            self.sent = (self.sent + 1) & 7;
            let frame = AshFrame {
                control,
                data: ezsp,
            };
            wire::write(&mut self.line, &frame).await.unwrap();
        }
        /// A response (extended frame format) to a command's sequence.
        async fn respond(&mut self, sequence: u8, id: u16, body: &[u8]) {
            let mut ezsp = vec![sequence, 0x80, 1];
            ezsp.extend(id.to_le_bytes());
            ezsp.extend(body);
            self.send(ezsp).await;
        }
        /// Acknowledge and answer the next command at once; returns its sequence and ID.
        async fn answer(&mut self, body: &[u8]) -> (u8, u16) {
            let command = self.data().await;
            self.ack(&command).await;
            let (sequence, id) = (
                command.data[0],
                u16::from_le_bytes([command.data[3], command.data[4]]),
            );
            self.respond(sequence, id, body).await;
            (sequence, id)
        }
    }
    /// Reset, then version negotiation for EZSP 19, which needs no second version command.
    async fn open() -> (Link, Ncp) {
        let (host, line) = tokio::io::duplex(4096);
        let opening = tokio::spawn(Link::open(host));
        let mut ncp = Ncp {
            line,
            sent: 0,
            received: 0,
        };
        loop {
            if let Some(frame) = wire::read(&mut ncp.line).await.unwrap()
                && frame.control == 0xc0
            {
                break;
            }
        }
        let rstack = AshFrame {
            control: 0xc1,
            data: vec![2, 0x02],
        };
        wire::write(&mut ncp.line, &rstack).await.unwrap();
        let version = ncp.data().await;
        assert_eq!(version.data[1..], [0, 0, 19]);
        ncp.ack(&version).await;
        ncp.send(vec![version.data[0], 0x80, 0, 19, 2, 0x32, 0x84])
            .await;
        let link = opening.await.unwrap().unwrap();
        assert_eq!((link.version, link.stack_version), (19, 0x8432));
        (link, ncp)
    }
    fn request(link: &Link, id: u16, limit: Duration) -> tokio::task::JoinHandle<Result<Vec<u8>>> {
        let link = link.clone();
        tokio::spawn(async move { link.request(id, vec![1], Instant::now() + limit).await })
    }
    /// The link still carries commands.
    async fn serves(link: &Link, ncp: &mut Ncp) {
        let next = request(link, 0x0052, Duration::from_secs(5));
        ncp.answer(&[7]).await;
        assert_eq!(next.await.unwrap().unwrap(), [7]);
        assert!(*link.health().borrow());
    }
    /// The NCP holds the ACK through four ASH retransmissions and answers 3 s after
    /// acknowledging: the response is accepted, because the silence window starts with the
    /// acknowledgement, not with the first transmission. The version command's quick ACK left
    /// t_rx_ack at 1.4 s (7/8 of 1.6 s), so the retransmissions come after 1.4, 4.2 (doubled
    /// to 2.8 s), 7.4 and 10.6 s (3.2 s each).
    #[tokio::test]
    async fn the_silence_window_starts_when_ash_has_the_request_acknowledged() {
        let (link, mut ncp) = open().await;
        let pending = request(&link, 0x0052, Duration::from_secs(30));
        let command = ncp.data().await;
        let sent = Instant::now();
        for _ in 0..4 {
            let again = ncp.data().await;
            assert_eq!(
                (again.control, again.data.as_slice()),
                (command.control | 0x08, command.data.as_slice())
            );
        }
        let held = sent.elapsed();
        assert!(
            (Duration::from_millis(10550)..Duration::from_millis(11200)).contains(&held),
            "{held:?}"
        );
        ncp.ack(&command).await;
        tokio::time::sleep(Duration::from_secs(3)).await;
        ncp.respond(command.data[0], 0x0052, &[7]).await;
        assert_eq!(pending.await.unwrap().unwrap(), [7]);
        assert!(*link.health().borrow());
        serves(&link, &mut ncp).await;
    }
    /// A caller whose deadline passes while ASH retransmits gets its timeout, but the link
    /// waits for the late response a full silence window after the acknowledgement instead of
    /// ending at the caller's deadline.
    #[tokio::test]
    async fn a_callers_deadline_during_retransmissions_does_not_end_the_link() {
        let (link, mut ncp) = open().await;
        let began = Instant::now();
        let pending = request(&link, 0x0052, Duration::from_secs(3));
        let command = ncp.data().await;
        // The first retransmission, after t_rx_ack (1.4 s), is acknowledged.
        let again = ncp.data().await;
        assert_eq!(again.control, command.control | 0x08);
        ncp.ack(&command).await;
        let acknowledged = Instant::now();
        let error = pending.await.unwrap().unwrap_err();
        assert!(
            format!("{error:#}").contains("deadline elapsed"),
            "{error:#}"
        );
        assert!(began.elapsed() < Duration::from_millis(3500));
        // The response 3.5 s after the acknowledgement: past the caller's deadline, within the
        // silence window. It is taken and dropped; the link stays up.
        tokio::time::sleep_until(acknowledged + Duration::from_millis(3500)).await;
        ncp.respond(command.data[0], 0x0052, &[7]).await;
        serves(&link, &mut ncp).await;
    }
    /// invalidCommand with the pending command's sequence fails that command with its
    /// EzspStatus and keeps the link.
    #[tokio::test]
    async fn an_invalid_command_answer_fails_its_command_and_keeps_the_link() {
        let (link, mut ncp) = open().await;
        let pending = request(&link, 0x00fe, Duration::from_secs(30));
        let command = ncp.data().await;
        ncp.ack(&command).await;
        // EZSP_ERROR_INVALID_FRAME_ID (0x31).
        ncp.respond(command.data[0], 0x0058, &[0x31]).await;
        let error = pending.await.unwrap().unwrap_err();
        assert!(
            format!("{error:#}").contains("command 00fe with EzspStatus 0x31"),
            "{error:#}"
        );
        assert!(*link.health().borrow());
        serves(&link, &mut ncp).await;
    }
    /// invalidCommand under another sequence while a command is pending can only be that
    /// command's: it fails at once instead of after the silence window, and the link stays.
    #[tokio::test]
    async fn an_invalid_command_with_another_sequence_fails_the_pending_command_at_once() {
        let (link, mut ncp) = open().await;
        let pending = request(&link, 0x00fe, Duration::from_secs(30));
        let command = ncp.data().await;
        ncp.ack(&command).await;
        let answered = Instant::now();
        // An NCP that could not parse the header answers with sequence 0.
        ncp.respond(command.data[0].wrapping_add(17), 0x0058, &[0x33])
            .await;
        let error = tokio::time::timeout(Duration::from_secs(1), pending)
            .await
            .expect("the pending command waited for the silence window")
            .unwrap()
            .unwrap_err();
        assert!(answered.elapsed() < Duration::from_secs(1));
        assert!(
            format!("{error:#}").contains("EzspStatus 0x33"),
            "{error:#}"
        );
        assert!(*link.health().borrow());
        serves(&link, &mut ncp).await;
    }
}
