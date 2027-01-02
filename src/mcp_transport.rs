//! Resource admission around the official SDK's stdio framing and lifecycle.
use rmcp::{
    RoleServer,
    model::{ErrorData, JsonRpcError, JsonRpcMessage, RequestId},
    service::{RxJsonRpcMessage, TxJsonRpcMessage},
    transport::{Transport, async_rw::AsyncRwTransport},
};
use std::{
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    sync::{Semaphore, watch},
};
const BYTES: usize = 256 * 1024;
type Fault = watch::Sender<Option<&'static str>>;
fn error(fault: &Fault, message: &'static str) -> io::Error {
    fault.send_replace(Some(message));
    io::Error::new(io::ErrorKind::InvalidData, message)
}
struct Input<R> {
    inner: R,
    fault: Fault,
    bytes: usize,
    depth: crate::json_input::Depth,
    tokens: f64,
    at: Instant,
}
impl<R: AsyncRead + Unpin> AsyncRead for Input<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        output: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let s = self.get_mut();
        let mut bytes = [0; 8192];
        let length = output.remaining().min(bytes.len());
        if length == 0 {
            return Poll::Ready(Ok(()));
        }
        let mut chunk = ReadBuf::new(&mut bytes[..length]);
        match Pin::new(&mut s.inner).poll_read(cx, &mut chunk) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
            Poll::Ready(Ok(())) => {}
        }
        for byte in chunk.filled() {
            if *byte == b'\n' {
                let now = Instant::now();
                s.tokens = (s.tokens + now.duration_since(s.at).as_secs_f64() * 20.0).min(40.0);
                s.at = now;
                if s.tokens < 1.0 {
                    return Poll::Ready(Err(error(&s.fault, "MCP input rate exceeded")));
                }
                s.tokens -= 1.0;
                s.bytes = 0;
                s.depth = Default::default();
                continue;
            }
            s.bytes += 1;
            if s.bytes > BYTES {
                return Poll::Ready(Err(error(&s.fault, "MCP input exceeds 256 KiB")));
            }
            if !s.depth.push(*byte) {
                return Poll::Ready(Err(error(&s.fault, "MCP JSON nesting exceeds 32")));
            }
        }
        output.put_slice(chunk.filled());
        Poll::Ready(Ok(()))
    }
}
struct Size(usize);
impl io::Write for Size {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.0 + bytes.len() > BYTES {
            return Err(io::Error::other("MCP result exceeds 256 KiB"));
        }
        self.0 += bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn size(value: &impl serde::Serialize) -> io::Result<usize> {
    let mut size = Size(1);
    serde_json::to_writer(&mut size, value)?;
    Ok(size.0)
}
pub(super) struct Bounded<R: AsyncRead + Unpin, W: AsyncWrite> {
    inner: AsyncRwTransport<RoleServer, Input<R>, W>,
    fault: Fault,
    failed: watch::Receiver<Option<&'static str>>,
    pending: Arc<Mutex<Vec<(RequestId, usize)>>>,
    output: Arc<Semaphore>,
}
impl<R: AsyncRead + Unpin + Send + 'static, W: AsyncWrite + Unpin + Send + 'static> Bounded<R, W> {
    pub(super) fn new(read: R, write: W) -> (Self, watch::Receiver<Option<&'static str>>) {
        let (fault, failed) = watch::channel(None);
        let input = Input {
            inner: read,
            fault: fault.clone(),
            bytes: 0,
            depth: Default::default(),
            tokens: 40.0,
            at: Instant::now(),
        };
        (
            Self {
                inner: AsyncRwTransport::new_server(input, write),
                fault,
                failed: failed.clone(),
                pending: Default::default(),
                output: Arc::new(Semaphore::new(BYTES)),
            },
            failed,
        )
    }
}
impl<R: AsyncRead + Unpin + Send + 'static, W: AsyncWrite + Unpin + Send + 'static>
    Transport<RoleServer> for Bounded<R, W>
{
    type Error = io::Error;
    fn send(
        &mut self,
        mut item: TxJsonRpcMessage<RoleServer>,
    ) -> impl Future<Output = io::Result<()>> + Send + 'static {
        let mut size = size(&item);
        // An oversized result answers its own request with an error instead of ending
        // the session; the client can ask for a smaller page.
        if size.is_err()
            && let JsonRpcMessage::Response(response) = &item
        {
            let reply = JsonRpcMessage::Error(JsonRpcError::new(
                Some(response.id.clone()),
                ErrorData::invalid_request(
                    "Result exceeds 256 KiB; request a smaller page or a single device.",
                    None,
                ),
            ));
            size = self::size(&reply);
            item = reply;
        }
        let id = match &item {
            JsonRpcMessage::Response(v) => Some(v.id.clone()),
            JsonRpcMessage::Error(v) => v.id.clone(),
            _ => None,
        };
        let output = self.output.clone();
        let pending = self.pending.clone();
        let fault = self.fault.clone();
        let send = self.inner.send(item);
        async move {
            let size = size.map_err(|_| error(&fault, "MCP result exceeds 256 KiB"))?;
            let _permit = output
                .try_acquire_many_owned(size as u32)
                .map_err(|_| error(&fault, "MCP output queue exceeds 256 KiB"))?;
            let result = tokio::time::timeout(Duration::from_secs(5), send)
                .await
                .map_err(|_| error(&fault, "MCP output stalled"))?
                .map_err(|_| error(&fault, "MCP output closed"));
            if let Some(id) = id {
                pending
                    .lock()
                    .unwrap()
                    .retain(|(pending, _)| pending != &id);
            }
            result
        }
    }
    async fn receive(&mut self) -> Option<RxJsonRpcMessage<RoleServer>> {
        let item = tokio::select! {
            biased;
            _=async{let _=self.failed.wait_for(Option::is_some).await;}=>return None,
            item=self.inner.receive()=>item?,
        };
        if let JsonRpcMessage::Request(request) = &item {
            let bytes = match size(&item) {
                Ok(bytes) => bytes,
                Err(_) => {
                    error(&self.fault, "MCP pending request exceeds 256 KiB");
                    return None;
                }
            };
            let mut pending = self.pending.lock().unwrap();
            if pending.len() >= 8
                || pending.iter().map(|(_, bytes)| bytes).sum::<usize>() + bytes > BYTES
                || pending.iter().any(|(id, _)| id == &request.id)
            {
                error(&self.fault, "MCP pending request limit or duplicate ID");
                return None;
            }
            pending.push((request.id.clone(), bytes));
        }
        Some(item)
    }
    async fn close(&mut self) -> io::Result<()> {
        self.pending.lock().unwrap().clear();
        tokio::time::timeout(Duration::from_secs(5), self.inner.close())
            .await
            .map_err(|_| error(&self.fault, "MCP transport close stalled"))?
    }
}
