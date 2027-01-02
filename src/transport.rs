//! Bounded coordinator transports with explicit settings and local ownership leases.
use crate::config::{ClientTls, NetworkConfig};
use anyhow::{Context, Result, bail};
use rustls::pki_types::{
    CertificateDer, PrivateKeyDer,
    pem::{self, PemObject},
};
use sha2::{Digest, Sha256};
use std::{net::SocketAddr, path::Path, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
};

pub trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}
/// A serial port that never blocks the async threads. The kernel calls behind a serial port
/// can wait for the line: a radio that holds its CTS line inactive under hardware flow control
/// never takes a write, so waiting for output to drain (`tcdrain`, which a stream's flush
/// does) never ends, and closing the port waits for the tty's closing wait (30 s by default on
/// Linux, about 30 s on Windows with CP210x); opening a port whose previous close still waits
/// waits for it too. So the port is opened on the blocking pool ([`open_serial`]); a flush
/// only hands the bytes to the kernel, which sends them; and the port is closed on the blocking
/// pool, after its unsent output was discarded and hardware flow control turned off, so that
/// the UART empties its FIFO and the close waits for nothing more; the tty's closing wait, a
/// setting of the system's port, is left as it is. The port keeps its coordinator lease until
/// it is closed, and a new connection to the same port waits for that close ([`closing`]).
#[cfg(feature = "radio-serial")]
struct Serial {
    port: Option<tokio_serial::SerialStream>,
    lease: Option<std::fs::File>,
    /// The lease's key.
    key: String,
}
#[cfg(feature = "radio-serial")]
impl Serial {
    fn port(&mut self) -> &mut tokio_serial::SerialStream {
        self.port.as_mut().expect("an open serial port")
    }
}
#[cfg(feature = "radio-serial")]
impl Drop for Serial {
    fn drop(&mut self) {
        let Some(mut port) = self.port.take() else {
            return;
        };
        let (lease, key) = (self.lease.take(), std::mem::take(&mut self.key));
        CLOSING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(key.clone());
        let close = move || {
            use tokio_serial::SerialPort;
            if let Err(error) = port.clear(tokio_serial::ClearBuffer::Output) {
                tracing::debug!(%error, "unsent serial output was not discarded before closing");
            }
            if let Err(error) = port.set_flow_control(tokio_serial::FlowControl::None) {
                tracing::debug!(%error, "hardware flow control was not turned off before closing");
            }
            drop(port);
            drop(lease);
            let mut closing = CLOSING.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(at) = closing.iter().position(|k| *k == key) {
                closing.swap_remove(at);
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn_blocking(close);
            }
            Err(_) => close(),
        }
    }
}
/// The lease keys of the serial ports this process is closing, once for each close under way.
#[cfg(feature = "radio-serial")]
static CLOSING: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
/// Whether this process is closing the port of the lease `key`.
#[cfg(feature = "radio-serial")]
fn closing(key: &str) -> bool {
    CLOSING
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .any(|k| k == key)
}
#[cfg(not(feature = "radio-serial"))]
fn closing(_key: &str) -> bool {
    false
}
/// Opens a serial port on the blocking pool and locks it for this process, keeping its
/// coordinator `lease` (of `key`) until it is closed, also when the caller stopped waiting for
/// the opening.
#[cfg(feature = "radio-serial")]
async fn open_serial(
    builder: tokio_serial::SerialPortBuilder,
    lease: std::fs::File,
    key: String,
) -> Result<Serial> {
    // The blocking pool runs inside the runtime, whose reactor takes the port.
    tokio::task::spawn_blocking(move || -> Result<_> {
        use tokio_serial::SerialPortBuilderExt;
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut serial = Serial {
            port: Some(
                builder
                    .open_native_async()
                    .context("open serial coordinator")?,
            ),
            lease: Some(lease),
            key,
        };
        #[cfg(unix)]
        serial
            .port()
            .set_exclusive(true)
            .context("lock serial coordinator")?;
        Ok(serial)
    })
    .await
    .context("the serial port's opening stopped")?
}
#[cfg(feature = "radio-serial")]
impl AsyncRead for Serial {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(self.get_mut().port()).poll_read(cx, buf)
    }
}
#[cfg(feature = "radio-serial")]
impl AsyncWrite for Serial {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(self.get_mut().port()).poll_write(cx, buf)
    }
    /// The bytes written are the kernel's to send; waiting until they left (`tcdrain`) would
    /// block an async thread for as long as the radio does not take them.
    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}
pub struct Stream {
    inner: Box<dyn Io>,
    /// The coordinator's lease; a serial port keeps its own until it is closed.
    _lease: Option<std::fs::File>,
}
#[cfg(test)]
impl Stream {
    /// The host's end of a line whose other end a test holds.
    pub(crate) fn of(line: tokio::io::DuplexStream) -> Self {
        Self {
            inner: Box::new(line),
            _lease: None,
        }
    }
}
impl AsyncRead for Stream {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}
impl AsyncWrite for Stream {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }
    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }
    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}
/// Whether the radio's protocol escapes XON and XOFF in its frames, so that software flow
/// control, which takes those bytes out of the stream, leaves its frames intact: EZSP's ASH,
/// Spinel's HDLC-lite and XBee API mode 2 do; ZNP, deCONZ's SLIP and ESPZB's SLIP do not.
pub fn escapes_flow_control(config: &NetworkConfig) -> bool {
    match config.backend.as_str() {
        "ezsp" | "ember" | "zhs" => true,
        "xbee" => config.xbee.as_ref().is_some_and(|x| x.api_mode == 2),
        _ => false,
    }
}
pub fn validate(config: &NetworkConfig) -> Result<()> {
    if let Some(path) = config.transport.strip_prefix("serial:") {
        if !cfg!(feature = "radio-serial") {
            bail!("serial transport is not compiled in this binary");
        }
        if !serial_path(path) || path.len() > 4096 || config.tls.is_some() {
            bail!(SERIAL_RULE);
        }
        let settings = config
            .serial
            .as_ref()
            .context("serial baud and flow_control must be explicit")?;
        if ![
            9600, 19200, 38400, 57600, 115200, 230400, 460800, 921600, 1000000, 2000000,
        ]
        .contains(&settings.baud)
            || !["none", "software", "hardware"].contains(&settings.flow_control.as_str())
        {
            bail!("unsupported serial baud or flow control");
        }
        if settings.flow_control == "software" && !escapes_flow_control(config) {
            bail!(
                "software flow control needs EmberZNet, ZigbeeHostStack or XBee API mode 2, whose frames escape XON and XOFF"
            );
        }
    } else {
        let (tls, address) = if let Some(address) = config.transport.strip_prefix("tls:") {
            (true, address)
        } else {
            (
                false,
                config
                    .transport
                    .strip_prefix("tcp:")
                    .context("transport requires serial:, tcp: or tls:")?,
            )
        };
        let address: SocketAddr = address
            .parse()
            .context("coordinator network transport must be an IP:port")?;
        if address.port() == 0 || address.ip().is_unspecified() || address.ip().is_multicast() {
            bail!("coordinator transport must identify a unicast destination");
        }
        if config.serial.is_some() || tls != config.tls.is_some() {
            bail!("transport options do not match selected protocol");
        }
        if let Some(tls) = &config.tls {
            rustls::pki_types::ServerName::try_from(tls.server_name.clone())
                .context("invalid TLS server name")?;
            if tls.client_identity.as_ref().is_some_and(|identity| {
                !identity.certificate_file.is_absolute() || !identity.private_key_file.is_absolute()
            }) {
                bail!("TLS client identity paths must be absolute");
            }
            if !tls.ca_file.is_absolute() {
                bail!("TLS CA path must be absolute");
            }
        }
    }
    Ok(())
}
pub fn bounded_pem(path: &Path, private: bool) -> Result<Vec<u8>> {
    crate::file_input::read(path, 65536, private)
}
/// Every certificate of a PEM file, in its order.
pub fn pem_certificates(pem: &[u8]) -> Result<Vec<CertificateDer<'static>>> {
    Ok(CertificateDer::pem_slice_iter(pem).collect::<std::result::Result<_, _>>()?)
}
/// The first PKCS #1, SEC1 or PKCS #8 private key of a PEM file; `None` when it holds none.
pub fn pem_private_key(pem: &[u8]) -> Result<Option<PrivateKeyDer<'static>>> {
    match PrivateKeyDer::from_pem_slice(pem) {
        Ok(key) => Ok(Some(key)),
        Err(pem::Error::NoItemsFound) => Ok(None),
        Err(error) => Err(error.into()),
    }
}
pub fn client_tls(config: &ClientTls) -> Result<tokio_rustls::TlsConnector> {
    client_tls_config(config).map(tokio_rustls::TlsConnector::from)
}
pub fn client_tls_config(config: &ClientTls) -> Result<Arc<rustls::ClientConfig>> {
    let ca = bounded_pem(&config.ca_file, false)?;
    let mut roots = rustls::RootCertStore::empty();
    for certificate in pem_certificates(&ca)? {
        roots.add(certificate)?;
    }
    if roots.is_empty() {
        bail!("TLS CA contains no certificates");
    }
    let builder = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])?
    .with_root_certificates(roots);
    let client = if let Some(identity) = &config.client_identity {
        let certificate = bounded_pem(&identity.certificate_file, false)?;
        let key = bounded_pem(&identity.private_key_file, true)?;
        builder.with_client_auth_cert(
            pem_certificates(&certificate)?,
            pem_private_key(&key)?.context("client private key missing")?,
        )?
    } else {
        builder.with_no_client_auth()
    };
    Ok(Arc::new(client))
}
/// What identifies the coordinator of `config` for its lease.
fn lease_key(config: &NetworkConfig) -> Result<String> {
    Ok(
        if let Some(path) = config.transport.strip_prefix("serial:") {
            #[cfg(not(windows))]
            let key = format!("serial:{}", std::fs::canonicalize(path)?.display());
            // Windows device names have no file to resolve; the normalized name identifies the port.
            #[cfg(windows)]
            let key = format!("serial:{}", windows_port(path).context(SERIAL_RULE)?);
            key
        } else {
            format!(
                "network:{}",
                config
                    .transport
                    .split_once(':')
                    .unwrap()
                    .1
                    .parse::<SocketAddr>()?
            )
        },
    )
}
fn lease(key: &str) -> Result<std::fs::File> {
    #[cfg(unix)]
    let uid = unsafe { libc::geteuid() };
    #[cfg(not(unix))]
    let uid = 0;
    let dir = std::env::temp_dir().join(format!("zeesm-coordinators-{uid}"));
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    if let Err(error) = builder.create(&dir)
        && error.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(error.into());
    }
    let metadata = std::fs::symlink_metadata(&dir)?;
    if !metadata.is_dir() {
        bail!("coordinator lease directory is not a directory");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if metadata.uid() != uid || metadata.permissions().mode() & 0o077 != 0 {
            bail!("coordinator lease directory must be private and owned by this account");
        }
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    let file = options.open(dir.join(hex::encode(Sha256::digest(key.as_bytes()))))?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        bail!("invalid coordinator lease file");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if metadata.uid() != uid || metadata.permissions().mode() & 0o077 != 0 {
            bail!("coordinator lease file permissions are unsafe");
        }
    }
    fs2::FileExt::try_lock_exclusive(&file)
        .context("coordinator is already owned by another local process")?;
    Ok(file)
}
pub async fn connect(config: &NetworkConfig) -> Result<Stream> {
    validate(config)?;
    // Sequential exclusive sessions in this process (inspect, erase, create, verify) hand the
    // coordinator over while the previous transport task is still releasing it; give that
    // owner a bounded moment before reporting another owner, and a serial port this process
    // is closing the time its close takes, which the kernel bounds.
    let contended = fs2::lock_contended_error().raw_os_error();
    let until = tokio::time::Instant::now() + Duration::from_secs(1);
    let key = lease_key(config)?;
    let lease = loop {
        match lease(&key) {
            Err(e)
                if (tokio::time::Instant::now() < until || closing(&key))
                    && e.downcast_ref::<std::io::Error>()
                        .is_some_and(|e| e.raw_os_error() == contended) =>
            {
                tokio::time::sleep(Duration::from_millis(25)).await
            }
            result => break result?,
        }
    };
    let (inner, lease): (Box<dyn Io>, _) = if let Some(path) =
        config.transport.strip_prefix("serial:")
    {
        #[cfg(feature = "radio-serial")]
        {
            let settings = config.serial.as_ref().unwrap();
            #[cfg(windows)]
            let path = format!(r"\\.\{}", windows_port(path).context(SERIAL_RULE)?);
            let builder = tokio_serial::new(path, settings.baud)
                .preserve_dtr_on_open()
                .flow_control(match settings.flow_control.as_str() {
                    "hardware" => tokio_serial::FlowControl::Hardware,
                    "software" => tokio_serial::FlowControl::Software,
                    _ => tokio_serial::FlowControl::None,
                });
            (Box::new(open_serial(builder, lease, key).await?), None)
        }
        #[cfg(not(feature = "radio-serial"))]
        {
            let _ = (path, lease);
            bail!("serial transport unavailable");
        }
    } else {
        let address = config
            .transport
            .split_once(':')
            .unwrap()
            .1
            .parse::<SocketAddr>()?;
        let stream = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(address))
            .await
            .context("coordinator connection deadline elapsed")??;
        stream.set_nodelay(true)?;
        if let Some(tls) = &config.tls {
            let connector = client_tls(tls)?;
            let name = rustls::pki_types::ServerName::try_from(tls.server_name.clone())?;
            (
                Box::new(
                    tokio::time::timeout(Duration::from_secs(5), connector.connect(name, stream))
                        .await
                        .context("coordinator TLS handshake deadline elapsed")??,
                ),
                Some(lease),
            )
        } else {
            (Box::new(stream), Some(lease))
        }
    };
    Ok(Stream {
        inner,
        _lease: lease,
    })
}

#[cfg(not(windows))]
const SERIAL_RULE: &str = "serial requires an absolute path and no TLS settings";
#[cfg(not(windows))]
fn serial_path(path: &str) -> bool {
    Path::new(path).is_absolute()
}
#[cfg(windows)]
const SERIAL_RULE: &str = "serial requires a COM port such as COM3 and no TLS settings";
#[cfg(windows)]
fn serial_path(path: &str) -> bool {
    windows_port(path).is_some()
}
/// A Windows serial port as its device name: `COM3` and `\\.\COM3` both give `COM3`. Other
/// device names (virtual or vendor ports) need the `\\.\` form.
#[cfg(windows)]
pub(crate) fn windows_port(path: &str) -> Option<String> {
    let (name, device) = match path.strip_prefix(r"\\.\") {
        Some(name) => (name, true),
        None => (path, false),
    };
    let safe = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    let com = safe
        && name.len() > 3
        && name[..3].eq_ignore_ascii_case("COM")
        && name[3..].bytes().all(|b| b.is_ascii_digit());
    (com || (safe && device)).then(|| name.to_ascii_uppercase())
}

#[cfg(all(test, feature = "radio-serial"))]
mod tests {
    use super::*;
    use crate::config::{RadioConfig, Serial, XBee};

    fn serial(backend: &str, flow_control: &str, api_mode: Option<u8>) -> NetworkConfig {
        let radio = RadioConfig {
            id: uuid::Uuid::nil(),
            name: String::new(),
            backend: backend.into(),
            transport: if cfg!(windows) {
                "serial:COM3"
            } else {
                "serial:/dev/ttyUSB0"
            }
            .into(),
            serial: Some(Serial {
                baud: 115200,
                flow_control: flow_control.into(),
            }),
            tls: None,
            xbee: api_mode.map(|api_mode| XBee { api_mode }),
        };
        crate::radio_check::Target::new(&radio, None).config
    }

    /// Software flow control takes XON and XOFF out of the byte stream, so only protocols that
    /// escape those bytes in their frames may use it; every protocol may use none or hardware.
    #[test]
    fn software_flow_control_needs_a_protocol_that_escapes_xon_and_xoff() {
        for (backend, api_mode) in [
            ("ezsp", None),
            ("ember", None),
            ("zhs", None),
            ("xbee", Some(2)),
        ] {
            validate(&serial(backend, "software", api_mode)).unwrap();
        }
        for (backend, api_mode) in [
            ("znp", None),
            ("deconz", None),
            ("espzb", None),
            ("xbee", Some(1)),
            ("", None),
        ] {
            let error = validate(&serial(backend, "software", api_mode)).unwrap_err();
            assert!(
                error.to_string().contains("escape XON and XOFF"),
                "{backend}: {error}"
            );
            validate(&serial(backend, "none", api_mode)).unwrap();
            validate(&serial(backend, "hardware", api_mode)).unwrap();
        }
        let error = validate(&serial("ezsp", "xon_xoff", None)).unwrap_err();
        assert_eq!(error.to_string(), "unsupported serial baud or flow control");
    }
}
