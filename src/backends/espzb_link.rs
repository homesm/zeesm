//! One bounded ESPZB command owner; identical-frame retries stay inside its dedup window.
use super::espzb_wire::{self as wire, Frame};
use age::secrecy::zeroize::{Zeroize, Zeroizing};
use anyhow::{Context, Result, bail};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{broadcast, mpsc, oneshot, watch},
    time::Instant,
};
/// Responses the NCP keeps for answering repeated requests (protocol §3).
const CACHED_RESPONSES: usize = 8;
struct Request {
    id: u16,
    data: Zeroizing<Vec<u8>>,
    deadline: Instant,
    reply: oneshot::Sender<Result<Reply>>,
}
enum Work {
    Request(Request),
    Release { sequence: u8, token: u64 },
}
pub struct Reply {
    pub sequence: u8,
    token: u64,
    pub data: Zeroizing<Vec<u8>>,
}
struct Pending {
    request: Request,
    sequence: u8,
    token: u64,
    wire: Zeroizing<Vec<u8>>,
    retry: Instant,
    attempts: u8,
}
#[derive(Clone)]
pub struct Link {
    requests: mpsc::Sender<Work>,
    frames: broadcast::Sender<Arc<Frame>>,
    alive: watch::Receiver<bool>,
    stop: watch::Sender<bool>,
    pub info: Info,
}
#[derive(Clone, Default)]
pub struct Info {
    pub major: u8,
    pub minor: u8,
    pub capabilities: u32,
    pub maximum: usize,
    pub inflight: u8,
    pub firmware: [u8; 3],
}
impl Info {
    pub fn parse(data: &[u8]) -> Result<Self> {
        if data.len() < 21 || data[0] != 1 || data[8] == 0 {
            bail!("unsupported ESPZB information or protocol version");
        }
        let maximum = u16::from_le_bytes([data[6], data[7]]) as usize;
        if maximum < 512 {
            bail!("ESPZB payload capacity below protocol minimum");
        }
        let mut offset = 18;
        // Three bounded UTF-8 strings are part of the capability handshake. Ignore appended minor-version fields.
        for _ in 0..3 {
            let n = *data.get(offset).context("truncated ESPZB information")? as usize;
            offset += 1;
            let value = data
                .get(offset..offset + n)
                .context("truncated ESPZB information")?;
            if std::str::from_utf8(value)?.chars().any(char::is_control) {
                bail!("invalid ESPZB information text");
            }
            offset += n;
        }
        Ok(Self {
            major: data[0],
            minor: data[1],
            capabilities: u32::from_le_bytes(data[2..6].try_into()?),
            maximum: maximum.min(wire::MAX_PAYLOAD),
            inflight: data[8],
            firmware: data[9..12].try_into()?,
        })
    }
}
impl Link {
    pub async fn open<T: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
        mut stream: T,
    ) -> Result<Self> {
        let (requests, mut rx) = mpsc::channel::<Work>(32);
        let (frames, _) = broadcast::channel(64);
        let bus = frames.clone();
        let (stop, mut cancelled) = watch::channel(false);
        let (live, alive) = watch::channel(true);
        crate::logging::spawn(async move {
            let mut decoder = wire::Decoder::default();
            let mut input = Zeroizing::new([0u8; 1024]);
            let mut pending = None::<Pending>;
            let mut next = 0usize;
            let mut token = 0u64;
            let mut reuse = [(Instant::now(), 0u64); 255];
            let mut notified = None::<u8>;
            let result:Result<()>=async{loop {
                let wake=pending.as_ref().map_or_else(||Instant::now()+Duration::from_secs(86400),|p|p.retry.min(p.request.deadline));
                tokio::select! {
                    _=cancelled.changed()=>{bail!("ESPZB link closed");},
                    input_read=stream.read(&mut *input)=>{
                        let n=input_read?;if n==0 {bail!("ESPZB transport closed");}
                        for b in &input[..n] {let Some(decoded)=decoder.push(*b) else {continue;};let Ok(frame)=decoded else {continue;};
                            if frame.kind==2 {
                                // APS confirms and Inter-PAN send confirmations use the original request
                                // sequence, not the notification counter.
                                if frame.id!=0x302&&frame.id!=super::espzb_touchlink::SEND_DONE {if let Some(last)=notified && frame.sequence!=(last+1)%255 {bail!("ESPZB notification gap");}notified=Some(frame.sequence);}
                                if frame.id==0xe06 {bail!("ESPZB rebooted during session");}
                                let _=bus.send(Arc::new(frame));continue;
                            }
                            if frame.kind!=1 {bail!("unexpected ESPZB host request");}
                            let Some(p)=pending.as_ref() else {continue;};if frame.sequence!=p.sequence {continue;}
                            if frame.id!=p.request.id {bail!("ESPZB response command mismatch");}
                            let p=pending.take().unwrap();let _=p.request.reply.send(Ok(Reply{sequence:p.sequence,token:p.token,data:frame.data}));
                        }
                        input.zeroize();
                    },
                    work=rx.recv(),if pending.is_none()=>{
                        match work {
                            Some(Work::Release{sequence,token})=>{if reuse[sequence as usize].1==token {reuse[sequence as usize].0=Instant::now()+Duration::from_secs(5);}},
                            Some(Work::Request(request))=>{
                                if request.reply.is_closed(){continue;}
                                let now=Instant::now();if now>=request.deadline {let _=request.reply.send(Err(anyhow::anyhow!("ESPZB request expired")));continue;}
                                let Some(index)=(0..255).map(|n|(next+n)%255).find(|i|reuse[*i].0<=now) else {let _=request.reply.send(Err(anyhow::anyhow!("ESPZB sequence budget exhausted")));continue;};
                                next=(index+1)%255;token=token.checked_add(1).context("ESPZB transaction identity exhausted")?;reuse[index]=(now+Duration::from_secs(if request.id==0x300 {35}else{5}),token);
                                let bytes=Zeroizing::new(wire::encode(0,request.id,index as u8,&request.data)?);tokio::time::timeout_at(request.deadline,stream.write_all(&bytes)).await??;
                                pending=Some(Pending{request,sequence:index as u8,token,wire:bytes,retry:now+Duration::from_secs(2),attempts:1});
                            },None=>break,
                        }
                    },
                    _=tokio::time::sleep_until(wake),if pending.is_some()=>{
                        let p=pending.as_mut().unwrap();if Instant::now()>=p.request.deadline || p.attempts>=3 {bail!("ESPZB response deadline elapsed");}
                        tokio::time::timeout_at(p.request.deadline,stream.write_all(&p.wire)).await??;p.attempts+=1;p.retry=Instant::now()+Duration::from_secs(2);
                    }
                }
            }Ok(())}.await;
            if let Some(p) = pending.take() {
                let _ = p
                    .request
                    .reply
                    .send(Err(anyhow::anyhow!("ESPZB command did not complete")));
            }
            let _ = live.send(false);
            if let Err(e) = result {
                tracing::debug!(error=%e,"ESPZB session closed");
            }
        });
        let mut link = Self {
            requests,
            frames,
            alive,
            stop,
            info: Info::default(),
        };
        let result = async {
            // The NCP answers a request identical to one of its last eight (command, sequence
            // number and payload) from its response cache without running it (protocol §3), and
            // every link numbers its requests from the same start. Pings with random payloads
            // push out whatever an earlier connection left there first, so no request of this
            // link is answered with another connection's response.
            for _ in 0..CACHED_RESPONSES {
                let probe: [u8; 8] = rand::random();
                let echo = link
                    .successful(0xe02, probe.to_vec(), super::aps::deadline())
                    .await?;
                if echo != probe {
                    bail!("ESPZB ping echo mismatch");
                }
            }
            Info::parse(
                &link
                    .successful(0xe00, vec![], super::aps::deadline())
                    .await?,
            )
        }
        .await;
        match result {
            Ok(info) => {
                link.info = info;
                Ok(link)
            }
            Err(e) => {
                link.close();
                Err(e)
            }
        }
    }
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<Frame>> {
        self.frames.subscribe()
    }
    pub fn health(&self) -> watch::Receiver<bool> {
        self.alive.clone()
    }
    pub fn close(&self) {
        let _ = self.stop.send(true);
    }
    pub async fn request(&self, id: u16, data: Vec<u8>, deadline: Instant) -> Result<Reply> {
        let data = Zeroizing::new(data);
        if data.len() > wire::MAX_PAYLOAD
            || (self.info.maximum != 0 && data.len() > self.info.maximum)
            || !*self.alive.borrow()
        {
            bail!("ESPZB request unavailable or over budget");
        }
        let deadline = deadline.min(super::aps::deadline());
        let (reply, rx) = oneshot::channel();
        self.requests
            .try_send(Work::Request(Request {
                id,
                data,
                deadline,
                reply,
            }))
            .map_err(|_| anyhow::anyhow!("ESPZB request queue unavailable"))?;
        tokio::time::timeout_at(deadline, rx)
            .await
            .context("ESPZB request deadline elapsed")?
            .context("ESPZB command owner stopped")?
    }
    pub async fn successful(&self, id: u16, data: Vec<u8>, deadline: Instant) -> Result<Vec<u8>> {
        let reply = self.request(id, data, deadline).await?;
        let Some((&status, body)) = reply.data.split_first() else {
            bail!("ESPZB response lacks status");
        };
        if status != 0 {
            bail!("ESPZB command {id:04x} rejected with status {status:02x}");
        }
        Ok(body.to_vec())
    }
    pub fn release(&self, reply: &Reply) {
        let _ = self.requests.try_send(Work::Release {
            sequence: reply.sequence,
            token: reply.token,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::DuplexStream;

    fn information() -> Vec<u8> {
        let mut data = vec![0; 21];
        data[0] = 1;
        data[1] = 1;
        data[6..8].copy_from_slice(&512u16.to_le_bytes());
        data[8] = 1;
        data[10] = 2;
        data
    }
    async fn read(stream: &mut DuplexStream) -> Frame {
        let mut decoder = wire::Decoder::default();
        loop {
            let byte = stream.read_u8().await.unwrap();
            if let Some(frame) = decoder.push(byte) {
                return frame.unwrap();
            }
        }
    }
    async fn handshake(stream: &mut DuplexStream) {
        // Eight pings with distinct random payloads clear the NCP's response cache first.
        let mut probes = vec![];
        for _ in 0..CACHED_RESPONSES {
            let ping = read(stream).await;
            assert_eq!((ping.id, ping.data.len()), (0xe02, 8));
            assert!(!probes.iter().any(|p: &Vec<u8>| p[..] == ping.data[..]));
            probes.push(ping.data.to_vec());
            let mut body = vec![0];
            body.extend(ping.data.iter());
            stream
                .write_all(&wire::encode(1, ping.id, ping.sequence, &body).unwrap())
                .await
                .unwrap();
        }
        let request = read(stream).await;
        assert_eq!(request.id, 0xe00);
        let mut body = vec![0];
        body.extend(information());
        stream
            .write_all(&wire::encode(1, request.id, request.sequence, &body).unwrap())
            .await
            .unwrap();
    }
    #[test]
    fn espzb_handshake_rejects_incompatible_and_truncated_capabilities() {
        let valid = information();
        assert_eq!(Info::parse(&valid).unwrap().maximum, 512);
        for size in 0..valid.len() {
            assert!(Info::parse(&valid[..size]).is_err());
        }
        for (index, value) in [(0, 2), (8, 0), (7, 1), (18, 255)] {
            let mut invalid = valid.clone();
            invalid[index] = value;
            assert!(Info::parse(&invalid).is_err());
        }
    }
    #[tokio::test]
    async fn espzb_response_retry_keeps_identity_and_excludes_interleaved_requests() {
        let (host, mut ncp) = tokio::io::duplex(4096);
        let server = crate::logging::spawn(async move {
            handshake(&mut ncp).await;
            let original = read(&mut ncp).await;
            assert_eq!(original.id, 0xe02);
            let retry = read(&mut ncp).await;
            assert_eq!(
                (retry.id, retry.sequence, &retry.data),
                (original.id, original.sequence, &original.data)
            );
            ncp.write_all(&wire::encode(1, retry.id, retry.sequence, &[0, 42]).unwrap())
                .await
                .unwrap();
            let next = read(&mut ncp).await;
            assert_eq!(next.id, 0xe03);
            assert_ne!(next.sequence, retry.sequence);
            ncp.write_all(&wire::encode(1, next.id, next.sequence, &[0, 43]).unwrap())
                .await
                .unwrap();
        });
        let link = Link::open(host).await.unwrap();
        let (first, second) = tokio::join!(
            link.successful(0xe02, vec![1, 2], super::super::aps::deadline()),
            link.successful(0xe03, vec![], super::super::aps::deadline())
        );
        assert_eq!(first.unwrap(), [42]);
        assert_eq!(second.unwrap(), [43]);
        server.await.unwrap();
    }
    #[tokio::test]
    async fn espzb_wrong_command_response_closes_session_without_success() {
        let (host, mut ncp) = tokio::io::duplex(4096);
        let server = crate::logging::spawn(async move {
            handshake(&mut ncp).await;
            let request = read(&mut ncp).await;
            ncp.write_all(&wire::encode(1, request.id + 1, request.sequence, &[0]).unwrap())
                .await
                .unwrap();
        });
        let link = Link::open(host).await.unwrap();
        assert!(
            link.successful(0xe02, vec![], super::super::aps::deadline())
                .await
                .is_err()
        );
        assert!(!*link.health().borrow());
        server.await.unwrap();
    }
    #[tokio::test]
    async fn espzb_notification_gap_closes_session_but_aps_confirm_is_not_a_counter() {
        let (host, mut ncp) = tokio::io::duplex(4096);
        let server = crate::logging::spawn(async move {
            handshake(&mut ncp).await;
            let request = read(&mut ncp).await;
            for (id, sequence) in [(3, 254), (0x302, 87), (3, 0), (3, 2)] {
                ncp.write_all(&wire::encode(2, id, sequence, &[2]).unwrap())
                    .await
                    .unwrap();
            }
            assert_eq!(request.id, 0xe02);
            tokio::time::sleep(Duration::from_millis(50)).await;
        });
        let link = Link::open(host).await.unwrap();
        let mut frames = link.subscribe();
        assert!(
            link.successful(0xe02, vec![], super::super::aps::deadline())
                .await
                .is_err()
        );
        assert!(!*link.health().borrow());
        for sequence in [254, 87, 0] {
            assert_eq!(frames.try_recv().unwrap().sequence, sequence);
        }
        assert!(frames.try_recv().is_err());
        server.await.unwrap();
    }
}
