//! Serialized bounded API requests with asynchronous explicit-receive indications.
use super::xbee_wire::{self as wire, Frame};
use anyhow::{Context, Result, bail};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{broadcast, mpsc, oneshot, watch},
    time::Instant,
};
struct Request {
    data: Vec<u8>,
    deadline: Instant,
    reply: oneshot::Sender<Result<Frame>>,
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
    indications: broadcast::Sender<Arc<Frame>>,
    alive: watch::Receiver<bool>,
    stop: Arc<tokio::sync::Notify>,
}
impl Link {
    pub fn open<T: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
        stream: T,
        escaped: bool,
    ) -> Self {
        Self::start(stream, escaped, true)
    }
    /// A creation session keeps the link across the reset/coordinator-started modem status
    /// that its own configuration write causes; it never carries device traffic.
    pub fn open_management<T: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
        stream: T,
        escaped: bool,
    ) -> Self {
        Self::start(stream, escaped, false)
    }
    fn start<T: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
        stream: T,
        escaped: bool,
        close_on_reset: bool,
    ) -> Self {
        let (mut reader, mut writer) = tokio::io::split(stream);
        let (frames, mut incoming) = mpsc::channel::<Result<Frame>>(64);
        let reader = Reader(crate::logging::spawn(async move {
            loop {
                let frame = wire::read(&mut reader, escaped).await;
                let failed = frame.is_err();
                if frames.send(frame).await.is_err() || failed {
                    break;
                }
            }
        }));
        let (requests, mut rx) = mpsc::channel::<Request>(32);
        let (indications, _) = broadcast::channel(128);
        let bus = indications.clone();
        let (live, alive) = watch::channel(true);
        let stop = Arc::new(tokio::sync::Notify::new());
        let stopping = stop.clone();
        crate::logging::spawn(async move {
            let _reader = reader;
            let mut pending = None::<Request>;
            let mut waiting = None::<Request>;
            let mut next = 1usize;
            let mut reuse_after = [Instant::now(); 256];
            loop {
                tokio::select! {
                    _=stopping.notified()=>break,
                    frame=incoming.recv()=>{
                        let frame=match frame {
                            Some(Ok(frame))=>frame,
                            Some(Err(error))=>{
                                if let Some(request)=pending.take(){let _=request.reply.send(Err(error).context("XBee frame reader failed"));}
                                break;
                            },
                            None=>break,
                        };let data=&frame.data;
                        if matches!(data[0],0x88|0x8b|0xa4){
                            if data.len()<2{break;}
                            if pending.as_ref().is_none_or(|r|r.data[1]!=data[1]){continue;}
                            let request=pending.take().unwrap();
                            let valid=match request.data[0]{0x08|0x09=>data[0]==0x88&&data.len()>=5&&data[2..4]==request.data[2..4],0x11=>data[0]==0x8b&&data.len()==7,0x24=>data[0]==0xa4&&data.len()==3,_=>false};
                            if !valid{let _=request.reply.send(Err(anyhow::anyhow!("XBee response correlation mismatch")));break;}
                            reuse_after[data[1]as usize]=Instant::now()+Duration::from_secs(5);let _=request.reply.send(Ok(frame));
                        }else{let reset=close_on_reset&&data[0]==0x8a&&data.get(1).is_some_and(|s|matches!(s,0|1|3|6));let _=bus.send(Arc::new(frame));if reset{break;}}
                    },
                    request=rx.recv(),if pending.is_none()&&waiting.is_none()=>{
                        let Some(request)=request else{break;};if request.reply.is_closed(){continue;}
                        waiting=Some(request);
                    },
                    // Every frame ID answered within 5 s: hold the request until the oldest
                    // becomes reusable (back-pressure) instead of failing it. ID 0 is never used.
                    _=tokio::time::sleep_until(*reuse_after[1..].iter().min().unwrap()),if pending.is_none()&&waiting.is_some()=>{},
                    _=async{if let Some(p)=&pending{tokio::time::sleep_until(p.deadline).await}else{std::future::pending::<()>().await}}=>break,
                }
                if pending.is_none()
                    && let Some(mut request) = waiting.take()
                {
                    if request.reply.is_closed() {
                        continue;
                    }
                    if Instant::now() >= request.deadline {
                        let _ = request.reply.send(Err(anyhow::anyhow!(
                            "XBee request expired before transmission"
                        )));
                        continue;
                    }
                    let Some(id) = (0..255)
                        .map(|i| 1 + (next + i - 1) % 255)
                        .find(|id| reuse_after[*id] <= Instant::now())
                    else {
                        waiting = Some(request);
                        continue;
                    };
                    next = 1 + id % 255;
                    request.data[1] = id as u8;
                    if !tokio::time::timeout_at(
                        request.deadline,
                        wire::write(
                            &mut writer,
                            &Frame {
                                data: request.data.clone(),
                            },
                            escaped,
                        ),
                    )
                    .await
                    .is_ok_and(|r| r.is_ok())
                    {
                        let _ = request
                            .reply
                            .send(Err(anyhow::anyhow!("XBee write failed")));
                        break;
                    }
                    pending = Some(request);
                }
            }
            let _ = live.send(false);
            if let Some(request) = waiting {
                let _ = request.reply.send(Err(anyhow::anyhow!("XBee link closed")));
            }
            if let Some(request) = pending {
                let _ = request.reply.send(Err(anyhow::anyhow!(
                    "XBee link closed or response deadline elapsed"
                )));
            }
        });
        Self {
            requests,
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
    pub async fn request(&self, data: Vec<u8>, deadline: Instant) -> Result<Frame> {
        if !*self.alive.borrow() {
            bail!("XBee link closed");
        }
        if data.len() > wire::MAX_FRAME
            || !((matches!(data.first(), Some(8 | 9)) && data.len() >= 4)
                || (data.first() == Some(&0x11) && data.len() >= 20)
                || (data.first() == Some(&0x24) && data.len() >= 29))
        {
            bail!("invalid XBee request frame");
        }
        let deadline = deadline.min(Instant::now() + Duration::from_secs(5));
        let (reply, rx) = oneshot::channel();
        self.requests
            .try_send(Request {
                data,
                deadline,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("XBee request queue unavailable"))?;
        tokio::time::timeout_at(deadline, rx)
            .await
            .context("XBee deadline elapsed")?
            .context("XBee request owner stopped")?
    }
    pub async fn at(&self, command: [u8; 2], value: &[u8], deadline: Instant) -> Result<Vec<u8>> {
        self.command(8, command, value, deadline).await
    }
    /// Queue a parameter; the firmware applies queued values with the next immediate command.
    pub async fn queued(&self, command: [u8; 2], value: &[u8], deadline: Instant) -> Result<()> {
        self.command(9, command, value, deadline).await.map(|_| ())
    }
    async fn command(
        &self,
        kind: u8,
        command: [u8; 2],
        value: &[u8],
        deadline: Instant,
    ) -> Result<Vec<u8>> {
        let mut data = vec![kind, 0];
        data.extend(command);
        data.extend(value);
        let reply = self.request(data, deadline).await?;
        if reply.data[4] != 0 {
            bail!("XBee AT command rejected with status {}", reply.data[4]);
        }
        Ok(reply.data[5..].to_vec())
    }
}
