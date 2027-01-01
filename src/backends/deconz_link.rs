use super::deconz_wire::{self as wire, Frame};
use anyhow::{Context, Result, bail};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{broadcast, mpsc, oneshot, watch},
    time::Instant,
};
struct Request {
    frame: Frame,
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
    frames: broadcast::Sender<Arc<Frame>>,
    alive: watch::Receiver<bool>,
    state: watch::Receiver<Option<u8>>,
    stop: Arc<tokio::sync::Notify>,
}
impl Link {
    pub fn open<T: AsyncRead + AsyncWrite + Unpin + Send + 'static>(stream: T) -> Self {
        let (mut reader, mut writer) = tokio::io::split(stream);
        let (tx, mut incoming) = mpsc::channel::<Result<Frame>>(64);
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
        let (frames, _) = broadcast::channel(128);
        let bus = frames.clone();
        let (live, alive) = watch::channel(true);
        let (state_tx, state) = watch::channel(None);
        let stop = Arc::new(tokio::sync::Notify::new());
        let stopping = stop.clone();
        crate::logging::spawn(async move {
            let _reader = reader;
            let mut pending = None::<Request>;
            let mut waiting = None::<Request>;
            let mut next = 0usize;
            let mut reuse_after = [Instant::now(); 256];
            loop {
                tokio::select! {
                    _=stopping.notified()=>break,
                    frame=incoming.recv()=>{
                        let Some(Ok(frame))=frame else{break;};
                        let notification=matches!(frame.command,0x0e|0x1c|0x1f);
                        let mut answered=None;
                        if !notification{
                            if pending.as_ref().is_none_or(|p|p.frame.sequence!=frame.sequence){continue;}
                            let request=pending.take().unwrap();
                            let valid=frame.command==request.frame.command&&(frame.status!=0||!matches!(frame.command,0x0a|0x0b)||frame.data().ok().and_then(|p|p.first())==request.frame.data().ok().and_then(|p|p.first()));
                            if !valid{let _=request.reply.send(Err(anyhow::anyhow!("deCONZ response correlation mismatch")));break;}
                            reuse_after[frame.sequence as usize]=Instant::now()+Duration::from_secs(5);
                            answered=Some(request.reply);
                        }
                        if frame.status==0{
                            let state=match frame.command{0x07|0x0e=>frame.payload.first().copied(),0x04|0x12|0x17=>frame.data().ok().and_then(|p|p.first()).copied(),_=>None};
                            if let Some(state)=state{let _=state_tx.send(Some(state));}
                        }
                        // After the state the answer carries: `pump` reads the state as soon as it has
                        // the answer, and would ask an emptied firmware queue once more, which ends
                        // the link.
                        if let Some(reply)=answered{let _=reply.send(Ok(frame.clone()));}
                        let _=bus.send(Arc::new(frame));
                    },
                    request=rx.recv(),if pending.is_none()&&waiting.is_none()=>{
                        let Some(request)=request else{break;};if request.reply.is_closed(){continue;}
                        waiting=Some(request);
                    },
                    // Every identifier answered within 5 s: hold the request until the oldest
                    // becomes reusable (back-pressure) instead of failing it and the link.
                    _=tokio::time::sleep_until(*reuse_after.iter().min().unwrap()),if pending.is_none()&&waiting.is_some()=>{},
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
                            "deCONZ request expired before transmission"
                        )));
                        continue;
                    }
                    let Some(id) = (0..256)
                        .map(|i| (next + i) % 256)
                        .find(|i| reuse_after[*i] <= Instant::now())
                    else {
                        waiting = Some(request);
                        continue;
                    };
                    next = (id + 1) % 256;
                    request.frame.sequence = id as u8;
                    if !tokio::time::timeout_at(
                        request.deadline,
                        wire::write(&mut writer, &request.frame),
                    )
                    .await
                    .is_ok_and(|r| r.is_ok())
                    {
                        let _ = request
                            .reply
                            .send(Err(anyhow::anyhow!("deCONZ write failed")));
                        break;
                    }
                    pending = Some(request);
                }
            }
            let _ = live.send(false);
            if let Some(request) = waiting {
                let _ = request
                    .reply
                    .send(Err(anyhow::anyhow!("deCONZ link closed")));
            }
            if let Some(request) = pending {
                let _ = request.reply.send(Err(anyhow::anyhow!(
                    "deCONZ link closed or deadline elapsed"
                )));
            }
        });
        Self {
            requests,
            frames,
            alive,
            state,
            stop,
        }
    }
    pub fn subscribe(&self) -> broadcast::Receiver<Arc<Frame>> {
        self.frames.subscribe()
    }
    pub fn health(&self) -> watch::Receiver<bool> {
        self.alive.clone()
    }
    pub fn state(&self) -> watch::Receiver<Option<u8>> {
        self.state.clone()
    }
    pub fn close(&self) {
        self.stop.notify_one();
    }
    pub async fn request(&self, frame: Frame, deadline: Instant) -> Result<Frame> {
        if !*self.alive.borrow() {
            bail!("deCONZ link closed");
        }
        if frame.payload.len() + 5 > wire::MAX_FRAME || frame.command == 0 {
            bail!("invalid deCONZ request");
        }
        let deadline = deadline.min(Instant::now() + Duration::from_secs(5));
        let (reply, rx) = oneshot::channel();
        self.requests
            .try_send(Request {
                frame,
                deadline,
                reply,
            })
            .map_err(|_| anyhow::anyhow!("deCONZ request queue unavailable"))?;
        tokio::time::timeout_at(deadline, rx)
            .await
            .context("deCONZ deadline elapsed")?
            .context("deCONZ owner stopped")?
    }
    pub async fn parameter(&self, id: u8, arg: &[u8], deadline: Instant) -> Result<Vec<u8>> {
        let mut data = vec![id];
        data.extend(arg);
        let reply = self.request(Frame::request(0x0a, &data), deadline).await?;
        if reply.status != 0 {
            bail!("deCONZ parameter rejected with status {}", reply.status);
        }
        let data = reply.data()?;
        if data.first() != Some(&id) {
            bail!("deCONZ parameter mismatch");
        }
        Ok(data[1..].to_vec())
    }
    pub async fn set_parameter(&self, id: u8, value: &[u8], deadline: Instant) -> Result<()> {
        let mut data = vec![id];
        data.extend(value);
        let response = self.request(Frame::request(0x0b, &data), deadline).await?;
        if response.status != 0 {
            bail!(
                "deCONZ parameter write rejected with status {}",
                response.status
            );
        }
        if response.data()? != [id] {
            bail!("deCONZ parameter write correlation mismatch");
        }
        Ok(())
    }
    /// Drain firmware queues on notifications; the caller owns and aborts this task on disconnect.
    pub fn pump(&self) -> tokio::task::JoinHandle<()> {
        let link = self.clone();
        crate::logging::spawn(async move {
            let result:Result<()>=async{
            let mut state=link.state();let mut health=link.health();let mut confirm_turn=true;
            loop{
                if !*health.borrow(){break;}
                let flags=*state.borrow_and_update();
                if let Some(flags)=flags&&flags&0x0c!=0{
                    let command=if flags&4!=0&&(flags&8==0||confirm_turn){4}else{0x17};confirm_turn = !confirm_turn;
                    let frame=Frame::request(command,if command==0x17{&[4]}else{&[]});
                    let response=link.request(frame,Instant::now()+Duration::from_secs(5)).await?;if response.status!=0{bail!("deCONZ firmware queue drain failed");}
                    continue;
                }
                tokio::select!{r=state.changed()=>{r?;},_=health.changed()=>{if !*health.borrow(){break;}}}
            }Ok(())
        }.await;
            if let Err(error) = result {
                tracing::warn!(%error,"deCONZ queue reader stopped");
                link.close();
            }
        })
    }
}
