//! Bounded HTTP/1.1 connections with concurrent, deadline-limited TLS handshakes.
use crate::config::{Api, Tls};
use anyhow::{Context, Result};
use axum::{Extension, Router, extract::ConnectInfo};
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use std::{future::Future, net::SocketAddr, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpListener,
    sync::{Semaphore, watch},
    task::JoinSet,
};
use tokio_rustls::TlsAcceptor;
#[derive(Clone)]
pub struct PeerUid(pub u32);

#[derive(Clone)]
pub(crate) struct TransferDeadlines {
    values: Arc<std::sync::Mutex<std::collections::BTreeMap<uuid::Uuid, tokio::time::Instant>>>,
    wake: watch::Sender<Option<tokio::time::Instant>>,
}
pub(crate) struct TransferGuard {
    id: uuid::Uuid,
    deadlines: TransferDeadlines,
}
impl TransferDeadlines {
    pub fn arm(&self, id: uuid::Uuid, deadline: tokio::time::Instant) -> TransferGuard {
        let mut values = self.values.lock().unwrap();
        values.insert(id, deadline);
        self.wake.send_replace(values.values().copied().min());
        TransferGuard {
            id,
            deadlines: self.clone(),
        }
    }
}
impl Drop for TransferGuard {
    fn drop(&mut self) {
        let mut values = self.deadlines.values.lock().unwrap();
        values.remove(&self.id);
        self.deadlines
            .wake
            .send_replace(values.values().copied().min());
    }
}
async fn transfer_expired(mut deadlines: watch::Receiver<Option<tokio::time::Instant>>) {
    loop {
        let next = *deadlines.borrow_and_update();
        match next {
            Some(deadline) => {
                tokio::select! {_=tokio::time::sleep_until(deadline)=>return, changed=deadlines.changed()=>{if changed.is_err(){return;}}}
            }
            None => {
                if deadlines.changed().await.is_err() {
                    return;
                }
            }
        }
    }
}

struct LimitedIo<T> {
    inner: T,
    _permit: tokio::sync::OwnedSemaphorePermit,
    write_stall: Option<std::pin::Pin<Box<tokio::time::Sleep>>>,
}
impl<T> LimitedIo<T> {
    fn new(inner: T, permit: tokio::sync::OwnedSemaphorePermit) -> Self {
        Self {
            inner,
            _permit: permit,
            write_stall: None,
        }
    }
    fn write_result(
        &mut self,
        cx: &mut std::task::Context<'_>,
        result: std::task::Poll<std::io::Result<usize>>,
    ) -> std::task::Poll<std::io::Result<usize>> {
        if result.is_ready() {
            self.write_stall = None;
            return result;
        }
        // Only blocked writes own a timer. Enforce this below HTTP/TLS buffers:
        // those layers may copy a body and release its owner before socket I/O.
        let timer = self
            .write_stall
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(Duration::from_secs(5))));
        if timer.as_mut().poll(cx).is_ready() {
            return std::task::Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "socket write stalled",
            )));
        }
        std::task::Poll::Pending
    }
}
impl<T: AsyncRead + Unpin> AsyncRead for LimitedIo<T> {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}
impl<T: AsyncWrite + Unpin> AsyncWrite for LimitedIo<T> {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        let result = std::pin::Pin::new(&mut this.inner).poll_write(cx, buf);
        this.write_result(cx, result)
    }
    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
    fn poll_write_vectored(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> std::task::Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        let result = std::pin::Pin::new(&mut this.inner).poll_write_vectored(cx, bufs);
        this.write_result(cx, result)
    }
    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        // A successful socket flush is not evidence of write progress and must
        // not clear a pending write's deadline.
        std::pin::Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }
    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

fn tls(config: &Tls) -> Result<(TlsAcceptor, [u8; 32])> {
    use sha2::{Digest, Sha256};
    let certificates = crate::transport::bounded_pem(&config.certificate_file, false)
        .context("read TLS certificate")?;
    let key = crate::transport::bounded_pem(&config.private_key_file, true)
        .context("read TLS private key")?;
    let mut digest = Sha256::new();
    digest.update((certificates.len() as u64).to_le_bytes());
    digest.update(&certificates);
    digest.update(&key);
    let fingerprint = digest.finalize().into();
    let certificates = crate::transport::pem_certificates(&certificates)?;
    let key = crate::transport::pem_private_key(&key)?.context("TLS private key missing")?;
    let mut server = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])?
    .with_no_client_auth()
    .with_single_cert(certificates, key)?;
    server.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok((TlsAcceptor::from(Arc::new(server)), fingerprint))
}
/// Own bound listeners and parsed TLS before any application/radio activation.
#[derive(Clone)]
pub struct Prepared {
    listener: Arc<TcpListener>,
    tls: Option<TlsAcceptor>,
    tls_fingerprint: Option<[u8; 32]>,
    #[cfg(unix)]
    unix: Option<Arc<BoundUnix>>,
}
impl Prepared {
    pub async fn bind(config: &Api) -> Result<Self> {
        let tls = config.tls.as_ref().map(tls).transpose()?;
        let (tls, tls_fingerprint) = tls
            .map(|(acceptor, hash)| (Some(acceptor), Some(hash)))
            .unwrap_or_default();
        let listener = TcpListener::bind(config.listen).await?;
        #[cfg(unix)]
        let unix = if config.unix_socket.as_os_str().is_empty() {
            None
        } else {
            Some(Arc::new(BoundUnix::bind(&config.unix_socket).await?))
        };
        #[cfg(not(unix))]
        if !config.unix_socket.as_os_str().is_empty() {
            anyhow::bail!("Unix socket requires a Unix host");
        }
        Ok(Self {
            listener: Arc::new(listener),
            tls,
            tls_fingerprint,
            #[cfg(unix)]
            unix,
        })
    }
    pub fn local_addr(&self) -> Result<SocketAddr> {
        Ok(self.listener.local_addr()?)
    }
    pub fn tls_changed(&self, other: &Self) -> bool {
        self.tls_fingerprint != other.tls_fingerprint
    }
    /// Reserve changed listeners and parse TLS while the current service stays usable.
    pub async fn reconfigure(&self, old: &Api, new: &Api) -> Result<Self> {
        let tls = new.tls.as_ref().map(tls).transpose()?;
        let (tls, tls_fingerprint) = tls
            .map(|(acceptor, hash)| (Some(acceptor), Some(hash)))
            .unwrap_or_default();
        let listener = if old.listen == new.listen {
            self.listener.clone()
        } else {
            Arc::new(TcpListener::bind(new.listen).await?)
        };
        #[cfg(unix)]
        let unix = if old.unix_socket == new.unix_socket {
            self.unix.clone()
        } else if new.unix_socket.as_os_str().is_empty() {
            None
        } else {
            Some(Arc::new(BoundUnix::bind(&new.unix_socket).await?))
        };
        #[cfg(not(unix))]
        anyhow::ensure!(
            new.unix_socket.as_os_str().is_empty(),
            "Unix socket requires a Unix host"
        );
        Ok(Self {
            listener,
            tls,
            tls_fingerprint,
            #[cfg(unix)]
            unix,
        })
    }
}
/// `connections` bounds open connections; its size follows the gateway's load.
pub async fn serve(
    prepared: Prepared,
    router: Router,
    connections: Arc<Semaphore>,
    shutdown: impl Future<Output = ()>,
) -> Result<()> {
    let Prepared {
        listener,
        tls,
        tls_fingerprint: _,
        #[cfg(unix)]
        unix,
    } = prepared;
    let mut tasks = JoinSet::new();
    let (stop, stopping) = watch::channel(false);
    #[cfg(unix)]
    let unix_task = unix.map(|bound| {
        tokio::spawn(serve_unix(
            bound,
            router.clone(),
            connections.clone(),
            stopping.clone(),
        ))
    });
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            _=&mut shutdown=>break,
            Some(result)=tasks.join_next(),if !tasks.is_empty()=>{if let Err(error)=result {tracing::warn!(%error,"HTTP connection task stopped");}},
            accepted=listener.accept()=>match accepted {
                Ok((stream,peer))=>{
                    let Ok(permit)=connections.clone().try_acquire_owned() else {drop(stream);continue;};
                    let _=stream.set_nodelay(true);
                    let tls=tls.clone();let router=router.clone();let stopping=stopping.clone();
                    tasks.spawn(async move {
                        let stream=LimitedIo::new(stream,permit);
                        if let Some(tls)=tls {
                            if let Ok(Ok(stream))=tokio::time::timeout(Duration::from_secs(5),tls.accept(stream)).await {connection(stream,peer,router,stopping).await;}
                        } else {connection(stream,peer,router,stopping).await;}
                    });
                }
                Err(error)=>{tracing::warn!(%error,"HTTP accept failed");tokio::time::sleep(Duration::from_millis(100)).await;}
            }
        }
    }
    let _ = stop.send(true);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    #[cfg(unix)]
    if let Some(mut task) = unix_task
        && tokio::time::timeout_at(deadline, &mut task).await.is_err()
    {
        task.abort();
    }
    if tokio::time::timeout_at(deadline, async {
        while tasks.join_next().await.is_some() {}
    })
    .await
    .is_err()
    {
        tasks.abort_all();
    }
    Ok(())
}

#[cfg(unix)]
struct BoundUnix {
    listener: tokio::net::UnixListener,
    path: std::path::PathBuf,
    inode: u64,
    device: u64,
}
#[cfg(unix)]
impl BoundUnix {
    async fn bind(path: &std::path::Path) -> Result<Self> {
        use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
        let parent = path.parent().context("Unix socket parent missing")?;
        if !parent.exists() {
            std::fs::create_dir_all(parent)?;
            std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o750))?;
        }
        let meta = std::fs::symlink_metadata(parent)?;
        // The containing directory must prevent another unprivileged user replacing the socket.
        let uid = unsafe { libc::geteuid() };
        if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o022 != 0 {
            anyhow::bail!(
                "Unix socket directory must be owned by the daemon UID and not writable by group/others"
            );
        }
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            if !meta.file_type().is_socket() || meta.uid() != uid {
                anyhow::bail!("refusing to replace non-owned Unix socket path");
            }
            match tokio::net::UnixStream::connect(path).await {
                Ok(_) => anyhow::bail!("another service owns the Unix socket"),
                Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => {
                    std::fs::remove_file(path)?
                }
                Err(error) => return Err(error.into()),
            }
        }
        let listener = tokio::net::UnixListener::bind(path)?;
        let meta = std::fs::symlink_metadata(path)?;
        let bound = Self {
            listener,
            path: path.into(),
            inode: meta.ino(),
            device: meta.dev(),
        };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))?;
        Ok(bound)
    }
}
#[cfg(unix)]
impl Drop for BoundUnix {
    fn drop(&mut self) {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        if std::fs::symlink_metadata(&self.path).is_ok_and(|m| {
            m.file_type().is_socket() && m.ino() == self.inode && m.dev() == self.device
        }) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}
#[cfg(unix)]
async fn serve_unix(
    bound: Arc<BoundUnix>,
    router: Router,
    connections: Arc<Semaphore>,
    mut stopping: watch::Receiver<bool>,
) {
    let mut tasks = JoinSet::new();
    loop {
        tokio::select! {
            _=async{let _=stopping.wait_for(|stopped|*stopped).await;}=>break,
            Some(_)=tasks.join_next(),if !tasks.is_empty()=>{},
            accepted=bound.listener.accept()=>{
                let Ok((stream,_))=accepted else {tokio::time::sleep(Duration::from_millis(100)).await;continue;};
                let Ok(permit)=connections.clone().try_acquire_owned()else{continue;};
                let Ok(credential)=stream.peer_cred()else{continue;};
                let router=router.clone().layer(Extension(PeerUid(credential.uid())));let stopping=stopping.clone();
                tasks.spawn(connection(LimitedIo::new(stream,permit),SocketAddr::from(([127,0,0,1],0)),router,stopping));
            }
        }
    }
    if tokio::time::timeout(Duration::from_secs(5), async {
        while tasks.join_next().await.is_some() {}
    })
    .await
    .is_err()
    {
        tasks.abort_all();
    }
}
async fn connection<T: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    stream: T,
    peer: SocketAddr,
    router: Router,
    mut stopping: watch::Receiver<bool>,
) {
    let (wake, deadlines) = watch::channel(None);
    let transfers = TransferDeadlines {
        values: Arc::new(std::sync::Mutex::new(Default::default())),
        wake,
    };
    let service = TowerToHyperService::new(
        router
            .layer(Extension(ConnectInfo(peer)))
            .layer(Extension(transfers)),
    );
    let mut builder = hyper::server::conn::http1::Builder::new();
    builder
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(5))
        .max_buf_size(256 * 1024)
        .keep_alive(true);
    let connection = builder
        .serve_connection(TokioIo::new(stream), service)
        .with_upgrades();
    tokio::pin!(connection);
    tokio::select! {_=&mut connection=>{},_=transfer_expired(deadlines)=>{},_=async{let _=stopping.wait_for(|stopped|*stopped).await;}=>{connection.as_mut().graceful_shutdown();let _=connection.await;}}
}

#[cfg(test)]
mod deadline_tests {
    use super::*;
    #[tokio::test]
    async fn transfer_deadline_closes_a_connection_even_when_the_client_stops_reading() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut client = tokio::net::TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (stream, peer) = listener.accept().await.unwrap();
        let router = Router::new().route(
            "/",
            axum::routing::get(
                |Extension(deadlines): Extension<TransferDeadlines>| async move {
                    let guard = deadlines.arm(
                        uuid::Uuid::new_v4(),
                        tokio::time::Instant::now() + Duration::from_millis(150),
                    );
                    let stream = futures_util::stream::unfold(guard, |guard| async move {
                        Some((
                            Ok::<_, std::io::Error>(axum::body::Bytes::from_static(&[0u8; 65536])),
                            guard,
                        ))
                    });
                    axum::body::Body::from_stream(stream)
                },
            ),
        );
        let (_stop, stopping) = watch::channel(false);
        let task = tokio::spawn(connection(stream, peer, router, stopping));
        tokio::io::AsyncWriteExt::write_all(
            &mut client,
            b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n",
        )
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(3), task)
            .await
            .unwrap()
            .unwrap();
    }
}
