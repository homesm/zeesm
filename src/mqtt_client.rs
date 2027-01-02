//! One bounded connector implementation over the explicitly selected MQTT wire version.
use crate::config::{ClientTls, Mqtt};
use anyhow::Result;
use rumqttc::{QoS, TlsConfiguration, Transport};
use std::{sync::Arc, time::Duration};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
pub(super) const INVENTORY_BYTES: usize = 4 * 1024 * 1024;
/// The broker answered a clean-session connection as if it kept a session: the connection is
/// closed and retried with the usual backoff.
fn stale_session() -> anyhow::Error {
    tracing::warn!(
        "MQTT broker reported a stored session for a clean-session connection; connection closed"
    );
    anyhow::anyhow!("MQTT broker reported a stored session for a clean session")
}
struct Payload {
    bytes: Vec<u8>,
    _reservation: OwnedSemaphorePermit,
}
impl AsRef<[u8]> for Payload {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}
fn reserve(bytes: Vec<u8>, topic: &String, pool: &Arc<Semaphore>) -> Result<axum::body::Bytes> {
    // Preserve ownership through the MQTT library's queue, retransmission state
    // and acknowledgement. Allow a second payload-sized encoding allocation.
    let charge = (bytes.capacity() + topic.capacity() + 128)
        .checked_mul(2)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| anyhow::anyhow!("MQTT payload budget overflow"))?;
    let permit = pool
        .clone()
        .try_acquire_many_owned(charge)
        .map_err(|_| anyhow::anyhow!("MQTT outbound byte budget reached"))?;
    Ok(axum::body::Bytes::from_owner(Payload {
        bytes,
        _reservation: permit,
    }))
}
fn password(path: &std::path::Path) -> Result<String> {
    let value = String::from_utf8(crate::file_input::read(path, 4096, true)?)?;
    if value.contains('\0') {
        anyhow::bail!("invalid MQTT password file");
    }
    Ok(value.trim_end_matches(['\r', '\n']).to_owned())
}
enum Sender {
    V4(rumqttc::AsyncClient),
    V5(rumqttc::v5::AsyncClient),
}
enum EventLoop {
    V4(Box<rumqttc::EventLoop>),
    V5(Box<rumqttc::v5::EventLoop>),
}
#[derive(Clone, Copy, Default)]
pub(super) struct Connection {
    pub generation: u64,
    pub ready: bool,
}
pub(super) struct Client {
    inner: Sender,
    connection: tokio::sync::watch::Receiver<Connection>,
    outbound: Arc<Semaphore>,
}
pub(super) struct Loop {
    inner: EventLoop,
    connection: tokio::sync::watch::Sender<Connection>,
}
pub(super) struct Publish {
    pub topic: String,
    pub payload: Vec<u8>,
    pub retain: bool,
}
pub(super) enum Event {
    Connected,
    Publish(Publish),
    Other,
}
fn qos5(q: QoS) -> rumqttc::v5::mqttbytes::QoS {
    match q {
        QoS::AtMostOnce => rumqttc::v5::mqttbytes::QoS::AtMostOnce,
        QoS::AtLeastOnce => rumqttc::v5::mqttbytes::QoS::AtLeastOnce,
        QoS::ExactlyOnce => rumqttc::v5::mqttbytes::QoS::ExactlyOnce,
    }
}
pub(super) struct Prepared {
    host: String,
    port: u16,
    v5: bool,
    tls: Option<Arc<rustls::ClientConfig>>,
    username: Option<String>,
    password: String,
}
impl Prepared {
    pub(super) fn new(config: &Mqtt) -> Result<Self> {
        let (host, port) = config.endpoint()?;
        let tls = config
            .tls
            .as_ref()
            .map(|t| {
                crate::transport::client_tls_config(&ClientTls {
                    server_name: host.clone(),
                    ca_file: t.ca_file.clone(),
                    client_identity: t.client_identity.clone(),
                })
            })
            .transpose()?;
        let password = config
            .password_file
            .as_ref()
            .map(|p| password(p))
            .transpose()?
            .unwrap_or_default();
        Ok(Self {
            host,
            port,
            v5: config.protocol == "5",
            tls,
            username: config.username.clone(),
            password,
        })
    }
}
pub(super) fn connect(
    prepared: &Prepared,
    client_id: &str,
    availability: &str,
    outbound: Arc<Semaphore>,
) -> (Client, Loop) {
    let host = prepared.host.clone();
    let port = prepared.port;
    let (status, connection) = tokio::sync::watch::channel(Connection::default());
    let tls = prepared.tls.clone();
    if prepared.v5 {
        let mut options = rumqttc::v5::MqttOptions::new(client_id, host, port);
        options.set_keep_alive(Duration::from_secs(30));
        options.set_clean_start(true);
        options.set_session_expiry_interval(Some(0));
        options.set_max_packet_size(Some(256 * 1024));
        options.set_receive_maximum(Some(4));
        options.set_outgoing_inflight_upper_limit(4);
        options.set_connection_timeout(5);
        options.set_last_will(rumqttc::v5::mqttbytes::v5::LastWill::new(
            availability,
            r#"{"state":"offline"}"#,
            qos5(QoS::AtLeastOnce),
            true,
            None,
        ));
        if let Some(tls) = tls {
            options.set_transport(Transport::Tls(TlsConfiguration::Rustls(tls)));
        }
        if let Some(user) = &prepared.username {
            options.set_credentials(user, &prepared.password);
        }
        let (client, events) = rumqttc::v5::AsyncClient::new(options, 4);
        (
            Client {
                inner: Sender::V5(client),
                connection,
                outbound,
            },
            Loop {
                inner: EventLoop::V5(Box::new(events)),
                connection: status,
            },
        )
    } else {
        let mut options = rumqttc::MqttOptions::new(client_id, host, port);
        options.set_keep_alive(Duration::from_secs(30));
        options.set_clean_session(true);
        options.set_max_packet_size(256 * 1024, INVENTORY_BYTES);
        options.set_inflight(4);
        let mut net = rumqttc::NetworkOptions::new();
        net.set_connection_timeout(5);
        options.set_last_will(rumqttc::LastWill::new(
            availability,
            r#"{"state":"offline"}"#,
            QoS::AtLeastOnce,
            true,
        ));
        if let Some(tls) = tls {
            options.set_transport(Transport::Tls(TlsConfiguration::Rustls(tls)));
        }
        if let Some(user) = &prepared.username {
            options.set_credentials(user, &prepared.password);
        }
        let (client, mut events) = rumqttc::AsyncClient::new(options, 4);
        events.set_network_options(net);
        (
            Client {
                inner: Sender::V4(client),
                connection,
                outbound,
            },
            Loop {
                inner: EventLoop::V4(Box::new(events)),
                connection: status,
            },
        )
    }
}
impl Client {
    pub fn connection(&self) -> tokio::sync::watch::Receiver<Connection> {
        self.connection.clone()
    }
    pub fn current(&self, generation: u64) -> bool {
        let state = *self.connection.borrow();
        state.ready && state.generation == generation
    }
    async fn send(&self, future: impl std::future::Future<Output = Result<()>>) -> Result<()> {
        let mut connection = self.connection.clone();
        if !connection.borrow_and_update().ready {
            anyhow::bail!("MQTT disconnected");
        }
        tokio::select! {
            result=tokio::time::timeout(Duration::from_secs(1),future)=>result??,
            _=connection.changed()=>anyhow::bail!("MQTT connection changed"),
        }
        Ok(())
    }
    pub async fn publish(
        &self,
        topic: impl Into<String>,
        qos: QoS,
        retain: bool,
        payload: impl Into<Vec<u8>>,
    ) -> Result<()> {
        let topic = topic.into();
        let payload = payload.into();
        self.publish_bounded(topic, qos, retain, payload, 256 * 1024)
            .await
    }
    pub async fn publish_inventory(&self, topic: String, payload: Vec<u8>) -> Result<()> {
        if !topic.ends_with("/bridge/devices")
            && !topic.ends_with("/bridge/groups")
            && !topic.ends_with("/bridge/response/networkmap")
        {
            anyhow::bail!("invalid inventory publication topic");
        }
        self.publish_bounded(topic, QoS::AtLeastOnce, false, payload, INVENTORY_BYTES)
            .await
    }
    async fn publish_bounded(
        &self,
        topic: String,
        qos: QoS,
        retain: bool,
        payload: Vec<u8>,
        limit: usize,
    ) -> Result<()> {
        if topic.len() + payload.len() + 16 > limit {
            anyhow::bail!("MQTT publication exceeds packet budget");
        }
        let payload = reserve(payload, &topic, &self.outbound)?;
        self.send(async {
            match &self.inner {
                Sender::V4(c) => c.publish_bytes(topic, qos, retain, payload).await?,
                Sender::V5(c) => c.publish_bytes(topic, qos5(qos), retain, payload).await?,
            };
            Ok(())
        })
        .await
    }
    pub async fn subscribe(&self, topic: impl Into<String>, qos: QoS) -> Result<()> {
        let topic = topic.into();
        self.send(async {
            match &self.inner {
                Sender::V4(c) => c.subscribe(topic, qos).await?,
                Sender::V5(c) => {
                    let command = ["/set", "/get", "/set/+", "/get/+", "/bridge/request/#"]
                        .iter()
                        .any(|suffix| topic.ends_with(suffix));
                    let mut filter = rumqttc::v5::mqttbytes::v5::Filter::new(topic, qos5(qos));
                    filter.preserve_retain = command;
                    c.subscribe_many([filter]).await?;
                }
            }
            Ok(())
        })
        .await
    }
    /// A clean DISCONNECT, so the broker discards the last-will availability message.
    pub async fn disconnect(&self) -> Result<()> {
        self.send(async {
            match &self.inner {
                Sender::V4(c) => c.disconnect().await?,
                Sender::V5(c) => c.disconnect().await?,
            };
            Ok(())
        })
        .await
    }
    pub async fn unsubscribe(&self, topic: impl Into<String>) -> Result<()> {
        let topic = topic.into();
        self.send(async {
            match &self.inner {
                Sender::V4(c) => c.unsubscribe(topic).await?,
                Sender::V5(c) => c.unsubscribe(topic).await?,
            };
            Ok(())
        })
        .await
    }
}
impl Loop {
    pub fn generation(&self) -> u64 {
        self.connection.borrow().generation
    }
    pub async fn poll(&mut self) -> Result<Event> {
        if !self.connection.borrow().ready {
            match &mut self.inner {
                EventLoop::V4(e) => {
                    e.clean();
                    e.pending.clear();
                }
                EventLoop::V5(e) => {
                    e.clean();
                    e.pending.clear();
                }
            }
        }
        let result: Result<Event> = async {
            Ok(match &mut self.inner {
                EventLoop::V4(e) => match e.poll().await? {
                    // A clean session has no state on the broker; a broker claiming one breaks
                    // the protocol, and the client closes the connection (MQTT 3.1.1 3.2.2.2).
                    rumqttc::Event::Incoming(rumqttc::Incoming::ConnAck(ack))
                        if ack.session_present =>
                    {
                        e.clean();
                        e.pending.clear();
                        return Err(stale_session());
                    }
                    rumqttc::Event::Incoming(rumqttc::Incoming::ConnAck(_)) => Event::Connected,
                    rumqttc::Event::Incoming(rumqttc::Incoming::Publish(p)) => {
                        Event::Publish(Publish {
                            topic: p.topic,
                            payload: p.payload.to_vec(),
                            retain: p.retain,
                        })
                    }
                    _ => Event::Other,
                },
                EventLoop::V5(e) => match e.poll().await? {
                    // Clean Start with a zero session expiry leaves no session (MQTT 5 3.2.2.1.1).
                    rumqttc::v5::Event::Incoming(rumqttc::v5::mqttbytes::v5::Packet::ConnAck(
                        ack,
                    )) if ack.session_present => {
                        e.clean();
                        e.pending.clear();
                        return Err(stale_session());
                    }
                    rumqttc::v5::Event::Incoming(rumqttc::v5::mqttbytes::v5::Packet::ConnAck(
                        _,
                    )) => Event::Connected,
                    rumqttc::v5::Event::Incoming(rumqttc::v5::mqttbytes::v5::Packet::Publish(
                        p,
                    )) => Event::Publish(Publish {
                        topic: std::str::from_utf8(&p.topic)?.into(),
                        payload: p.payload.to_vec(),
                        retain: p.retain,
                    }),
                    _ => Event::Other,
                },
            })
        }
        .await;
        if matches!(result, Ok(Event::Connected)) {
            self.connection.send_modify(|s| {
                s.generation = s.generation.wrapping_add(1);
                s.ready = true;
            });
        } else if result.is_err() && self.connection.borrow().ready {
            self.connection.send_modify(|s| {
                s.generation = s.generation.wrapping_add(1);
                s.ready = false;
            });
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn publication_budget_follows_shared_bytes_through_clones_and_slices() {
        let pool = Arc::new(Semaphore::new(4096));
        let topic = "test/device".to_string();
        let bytes = reserve(vec![7; 1024], &topic, &pool).unwrap();
        let remaining = pool.available_permits();
        assert!(remaining < 2048);
        assert!(reserve(vec![8; 1024], &topic, &pool).is_err());
        let queued = bytes.clone();
        let inflight = queued.slice(128..256);
        drop(bytes);
        drop(queued);
        assert_eq!(pool.available_permits(), remaining);
        assert_eq!(inflight.len(), 128);
        drop(inflight);
        assert_eq!(pool.available_permits(), 4096);
        let recovered = reserve(vec![9; 1024], &topic, &pool).unwrap();
        assert_eq!(recovered[0], 9);
        drop(recovered);
        assert_eq!(pool.available_permits(), 4096);
    }

    /// A one-connection broker on the wire: it reads CONNECT, answers CONNACK with the given
    /// Session Present flag and reports whether the client then closed the connection.
    async fn connack_broker(
        v5: bool,
        session_present: bool,
    ) -> (u16, tokio::task::JoinHandle<bool>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let broker = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            assert_eq!(socket.read_u8().await.unwrap() >> 4, 1, "CONNECT expected");
            let (mut length, mut scale) = (0usize, 1usize);
            loop {
                let byte = socket.read_u8().await.unwrap();
                length += usize::from(byte & 127) * scale;
                if byte & 128 == 0 {
                    break;
                }
                scale *= 128;
            }
            let mut body = vec![0; length];
            socket.read_exact(&mut body).await.unwrap();
            let flag = u8::from(session_present);
            let connack: &[u8] = if v5 {
                &[0x20, 3, flag, 0, 0]
            } else {
                &[0x20, 2, flag, 0]
            };
            socket.write_all(connack).await.unwrap();
            let mut rest = [0u8; 64];
            matches!(
                tokio::time::timeout(Duration::from_secs(3), socket.read(&mut rest)).await,
                Ok(Ok(0))
            )
        });
        (port, broker)
    }

    #[tokio::test]
    async fn a_broker_claiming_a_stored_session_for_a_clean_session_is_disconnected() {
        for v5 in [false, true] {
            for session_present in [true, false] {
                let (port, broker) = connack_broker(v5, session_present).await;
                let prepared = Prepared {
                    host: "127.0.0.1".into(),
                    port,
                    v5,
                    tls: None,
                    username: None,
                    password: String::new(),
                };
                let (client, mut events) = connect(
                    &prepared,
                    "session-test",
                    "test/bridge/state",
                    Arc::new(Semaphore::new(1 << 20)),
                );
                let event = events.poll().await;
                if session_present {
                    let error = event.err().expect("a stored session is refused");
                    assert!(error.to_string().contains("stored session"), "{error}");
                    assert!(!client.connection().borrow().ready);
                    assert!(broker.await.unwrap(), "the client closes the connection");
                } else {
                    assert!(matches!(event, Ok(Event::Connected)), "v5={v5}");
                    assert!(client.connection().borrow().ready);
                    drop(events);
                    broker.abort();
                }
            }
        }
    }

    #[tokio::test]
    async fn mqtt_ownership_and_api_snapshots_share_admission_and_release() {
        use crate::app::{Action, App};
        // No network runs, so the pool holds one 4 MiB unit (see `sizing`).
        let limit = 4 * 1024 * 1024;
        let dir = tempfile::tempdir().unwrap();
        let config: crate::config::Config =
            toml::from_str(&format!("data_dir={:?}\n", dir.path().to_string_lossy())).unwrap();
        let app = App::start(config).await.unwrap();
        let pool = app.outbound_bytes.clone();
        assert_eq!(pool.available_permits(), limit);
        let query = |cursor| Action::Query {
            collection: "profiles".into(),
            id: None,
            limit: 1,
            cursor,
        };
        let first = app.call("admin", query(None)).await.unwrap();
        let mut cursor = first["next_cursor"].as_str().map(String::from);
        assert!(cursor.is_some(), "fixture must retain a REST snapshot");
        let snapshot_bytes = limit - pool.available_permits();
        assert!(snapshot_bytes > 1024);
        let topic = "fixture/bridge/devices".to_string();
        let overhead = 2 * (topic.capacity() + 128);
        // Hold realistic inventory-sized publications through shared-byte
        // slices, as a queue or retransmission owner can do. Every payload
        // remains within the MQTT packet limit.
        let mut slices = Vec::new();
        while pool.available_permits() >= overhead + 2 {
            let size = if pool.available_permits() > 4 * 1024 * 1024 {
                1024 * 1024
            } else {
                (pool.available_permits() - overhead) / 2
            };
            let bytes = reserve(vec![0; size], &topic, &pool).unwrap();
            let retransmission = bytes.clone();
            slices.push(retransmission.slice(0..size.min(1)));
        }
        assert!(reserve(vec![0; 1024], &topic, &pool).is_err());
        assert!(pool.available_permits() < 2);
        assert_eq!(
            app.call("admin", query(None)).await.unwrap_err().code,
            "resource_limit"
        );
        assert_eq!(
            app.freeze_stream_snapshot("admin", Default::default())
                .await
                .err()
                .unwrap()
                .code,
            "resource_limit"
        );
        // Budget pressure cannot block authorization or completing a cursor
        // whose data already owns its reservation.
        app.call("admin", Action::Authorize).await.unwrap();
        while let Some(next) = cursor {
            let page = app.call("admin", query(Some(next))).await.unwrap();
            cursor = page["next_cursor"].as_str().map(String::from);
        }
        assert!(pool.available_permits() >= snapshot_bytes);
        assert!(pool.available_permits() <= snapshot_bytes + 1);
        drop(slices);
        assert_eq!(pool.available_permits(), limit);
        let recovered = app
            .freeze_stream_snapshot("admin", Default::default())
            .await
            .unwrap();
        assert!(pool.available_permits() < limit);
        drop(recovered);
        assert_eq!(pool.available_permits(), limit);
        app.shutdown().await.unwrap();
    }
}
