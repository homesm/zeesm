//! Readiness notification for a service manager (systemd `Type=notify`): one datagram to the
//! socket named by `NOTIFY_SOCKET` when the API is ready. Without that variable nothing is
//! sent; no task, buffer or socket stays open afterwards.
use anyhow::{Result, bail, ensure};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixDatagram;

const READY: &[u8] = b"READY=1\nSTATUS=API ready";

/// Tell the service manager that started this daemon, if any, that the API is ready.
pub fn ready() -> Result<()> {
    match std::env::var_os("NOTIFY_SOCKET") {
        Some(socket) => notify(&socket, READY),
        None => Ok(()),
    }
}

/// Send one notification to an absolute socket path, or to a Linux abstract socket written
/// with a leading `@`.
pub fn notify(socket: &OsStr, message: &[u8]) -> Result<()> {
    let sender = UnixDatagram::unbound()?;
    let sent = match socket.as_bytes().split_first() {
        Some((b'@', name)) => send_abstract(&sender, name, message)?,
        Some((b'/', _)) => sender.send_to(message, socket)?,
        _ => bail!("NOTIFY_SOCKET must name an absolute path or an abstract socket"),
    };
    ensure!(
        sent == message.len(),
        "the service manager received a partial notification"
    );
    Ok(())
}

#[cfg(target_os = "linux")]
fn send_abstract(sender: &UnixDatagram, name: &[u8], message: &[u8]) -> Result<usize> {
    use std::os::linux::net::SocketAddrExt;
    let address = std::os::unix::net::SocketAddr::from_abstract_name(name)?;
    Ok(sender.send_to_addr(message, &address)?)
}
#[cfg(not(target_os = "linux"))]
fn send_abstract(_: &UnixDatagram, _: &[u8], _: &[u8]) -> Result<usize> {
    bail!("abstract notification sockets exist only on Linux")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn received(socket: &UnixDatagram) -> Vec<u8> {
        socket
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let mut buffer = [0u8; 256];
        let length = socket.recv(&mut buffer).unwrap();
        buffer[..length].to_vec()
    }

    #[test]
    fn readiness_reaches_a_socket_path_and_refuses_relative_names() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("notify");
        let manager = UnixDatagram::bind(&path).unwrap();
        notify(path.as_os_str(), READY).unwrap();
        assert_eq!(received(&manager), b"READY=1\nSTATUS=API ready");
        assert!(notify(OsStr::new("notify"), READY).is_err());
        assert!(notify(OsStr::new(""), READY).is_err());
        // A socket nobody listens on is an error, not a silent success.
        std::fs::remove_file(&path).unwrap();
        assert!(notify(path.as_os_str(), READY).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn readiness_reaches_an_abstract_socket() {
        use std::os::linux::net::SocketAddrExt;
        let name = format!("zeesm-notify-test-{}", std::process::id());
        let address = std::os::unix::net::SocketAddr::from_abstract_name(name.as_bytes()).unwrap();
        let manager = UnixDatagram::bind_addr(&address).unwrap();
        notify(OsStr::new(&format!("@{name}")), b"READY=1").unwrap();
        assert_eq!(received(&manager), b"READY=1");
    }
}
