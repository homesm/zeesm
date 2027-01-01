//! Reservations bound decoded coordinator events until the actor finishes processing.
use super::{Descriptor, Event, Reply, Report};
use anyhow::{Result, bail};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicU32, Ordering},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc};

const BYTES: usize = 384 * 1024;
const ITEMS: usize = 64;
const DATA_BYTES: usize = BYTES - 96 * 1024;
const DATA_ITEMS: usize = ITEMS - 8;
pub struct Queued {
    pub event: Event,
    pub generation: uuid::Uuid,
    _reservation: Reservation,
}
struct Reservation {
    _bytes: OwnedSemaphorePermit,
    _items: OwnedSemaphorePermit,
    _data: Option<(OwnedSemaphorePermit, OwnedSemaphorePermit)>,
}
pub struct Hub(mpsc::Sender<Queued>);
/// The gateway stopped receiving this network's events; a radio worker then ends its link.
#[derive(Debug)]
pub struct Closed;
impl std::fmt::Display for Closed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("coordinator event receiver stopped")
    }
}
impl std::error::Error for Closed {}
#[derive(Clone)]
pub struct Sender {
    generation: uuid::Uuid,
    tx: mpsc::Sender<Queued>,
    bytes: Arc<Semaphore>,
    items: Arc<Semaphore>,
    data_bytes: Arc<Semaphore>,
    data_items: Arc<Semaphore>,
    lost: Arc<AtomicBool>,
    /// Failed attachments since the last Online; paces this worker's next attempt.
    failures: Arc<AtomicU32>,
    /// Set by the actor once the reconnection limit has passed without a backup radio.
    slow: Arc<AtomicBool>,
    /// Set by the actor while a firmware update asks its device to poll fast at check-ins.
    fast_poll: Arc<crate::ota::FastPoll>,
}
pub fn channel() -> (Hub, mpsc::Receiver<Queued>) {
    let (tx, rx) = mpsc::channel(256);
    (Hub(tx), rx)
}
impl Hub {
    pub fn network(&self) -> Sender {
        Sender {
            generation: uuid::Uuid::new_v4(),
            tx: self.0.clone(),
            bytes: Arc::new(Semaphore::new(BYTES)),
            items: Arc::new(Semaphore::new(ITEMS)),
            data_bytes: Arc::new(Semaphore::new(DATA_BYTES)),
            data_items: Arc::new(Semaphore::new(DATA_ITEMS)),
            lost: Arc::new(AtomicBool::new(false)),
            failures: Arc::new(AtomicU32::new(0)),
            slow: Arc::new(AtomicBool::new(false)),
            fast_poll: Arc::default(),
        }
    }
}
fn data(event: &Event) -> bool {
    matches!(
        event,
        Event::Reports { .. }
            | Event::ClusterCommand { .. }
            | Event::Device { .. }
            | Event::InterviewFailed { .. }
            | Event::InventoryPage { .. }
            | Event::Progress { .. }
    )
}
impl Sender {
    pub fn generation(&self) -> uuid::Uuid {
        self.generation
    }
    /// The switch the actor sets to make this worker's later attempts slow.
    pub fn slow_switch(&self) -> Arc<AtomicBool> {
        self.slow.clone()
    }
    /// The fast-poll target the actor sets for this worker's firmware update.
    pub fn fast_poll(&self) -> Arc<crate::ota::FastPoll> {
        self.fast_poll.clone()
    }
    /// The Check-in Response payload for a device's check-in now (`crate::ota::FastPoll`).
    pub fn check_in_response(&self, ieee: &str) -> [u8; 3] {
        self.fast_poll
            .check_in_response(ieee, tokio::time::Instant::now())
    }
    pub fn mark_loss(&self) {
        self.lost.store(true, Ordering::Relaxed);
    }
    /// Report input lost while the link stays up, as one `InputLost` event. A full queue
    /// refuses it and `try_send` marks the loss again, so the next report, or the link's end
    /// as overload, still carries it.
    pub fn report_loss(&self, network: uuid::Uuid) {
        if !self.lost.swap(false, Ordering::Relaxed) {
            return;
        }
        if self.try_send(Event::InputLost { network }).is_err() {
            tracing::debug!("lost coordinator input not yet reported: the event queue is full");
        }
    }
    /// Sleep before the next attachment attempt after a reported failure. The wait grows
    /// with consecutive failures, and is slow once the actor has passed the limit; the actor
    /// applies the same schedule, the switch and the limit, and removes the worker when it
    /// stops retrying.
    pub async fn reconnect_pause(&self) {
        let attempt = self
            .failures
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1);
        let wait = if self.slow.load(Ordering::Relaxed) {
            super::slow_reconnect_delay()
        } else {
            super::reconnect_delay(attempt)
        };
        tokio::time::sleep(wait).await;
    }
    fn prepare(&self, event: Event) -> Event {
        if let Event::Offline {
            network,
            diagnostic,
        } = event
        {
            if self.lost.swap(false, Ordering::Relaxed) {
                return Event::Overloaded { network };
            }
            Event::Offline {
                network,
                diagnostic,
            }
        } else {
            if matches!(event, Event::Online { .. }) {
                self.failures.store(0, Ordering::Relaxed);
                self.slow.store(false, Ordering::Relaxed);
            }
            event
        }
    }
    fn size(&self, event: &Event) -> Result<u32> {
        let bytes = event_cost(event);
        if bytes > if data(event) { DATA_BYTES } else { BYTES } {
            self.mark_loss();
            bail!("decoded coordinator event exceeds byte budget");
        }
        Ok(bytes as u32)
    }
    pub async fn send(&self, event: Event) -> Result<()> {
        let completion = match &event {
            Event::Completed { id, .. } => Some(*id),
            _ => None,
        };
        let result = self.enqueue(event).await;
        if result.is_err()
            && let Some(id) = completion
        {
            // A missing oversized completion must not leave a transmitted operation running.
            self.enqueue(Event::Failed {
                id,
                uncertain: true,
                message:
                    "coordinator completion could not be processed within its budget; no replay"
                        .into(),
                code: None,
            })
            .await?;
        }
        result
    }
    async fn enqueue(&self, event: Event) -> Result<()> {
        let event = self.prepare(event);
        let bytes = self.size(&event)?;
        match &event {
            Event::Completed { id, .. } => {
                tracing::debug!(operation = %id, "coordinator command completed")
            }
            Event::Failed { id, uncertain, .. } => {
                tracing::debug!(operation = %id, uncertain, "coordinator command failed")
            }
            _ => tracing::trace!(event = kind(&event), bytes, "coordinator event"),
        }
        let result = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let data = if data(&event) {
                Some((
                    self.data_items.clone().acquire_owned().await?,
                    self.data_bytes.clone().acquire_many_owned(bytes).await?,
                ))
            } else {
                None
            };
            let reservation = Reservation {
                _items: self.items.clone().acquire_owned().await?,
                _bytes: self.bytes.clone().acquire_many_owned(bytes).await?,
                _data: data,
            };
            self.tx
                .send(Queued {
                    event,
                    generation: self.generation,
                    _reservation: reservation,
                })
                .await
                .map_err(|_| anyhow::Error::from(Closed))
        })
        .await;
        match result {
            Ok(result) => result,
            Err(_) => {
                self.mark_loss();
                bail!("coordinator event queue stalled");
            }
        }
    }
    pub fn try_send(&self, event: Event) -> Result<()> {
        // Counted traffic evidence is optional too: a full queue leaves it uncounted.
        let optional = matches!(
            event,
            Event::Progress { .. } | Event::Undelivered { .. } | Event::TimeRequested { .. }
        );
        let event = self.prepare(event);
        let result = (|| {
            let bytes = self.size(&event)?;
            let data = if data(&event) {
                Some((
                    self.data_items.clone().try_acquire_owned()?,
                    self.data_bytes.clone().try_acquire_many_owned(bytes)?,
                ))
            } else {
                None
            };
            let reservation = Reservation {
                _items: self.items.clone().try_acquire_owned()?,
                _bytes: self.bytes.clone().try_acquire_many_owned(bytes)?,
                _data: data,
            };
            self.tx
                .try_send(Queued {
                    event,
                    generation: self.generation,
                    _reservation: reservation,
                })
                .map_err(|_| anyhow::anyhow!("coordinator event queue unavailable"))
        })();
        if result.is_err() && !optional {
            self.mark_loss();
        }
        result
    }
}
fn descriptors(values: &Vec<Descriptor>) -> usize {
    values.capacity() * std::mem::size_of::<Descriptor>()
        + values.iter().map(descriptor).sum::<usize>()
}
fn descriptor(v: &Descriptor) -> usize {
    v.ieee.capacity()
        + v.manufacturer.capacity()
        + v.model.capacity()
        + v.firmware.as_ref().map_or(0, String::capacity)
        + 2 * (v.clusters.capacity() + v.output_clusters.capacity())
        + v.interview_attributes.capacity() * std::mem::size_of::<super::InterviewAttribute>()
        + v.additional_endpoints.capacity() * std::mem::size_of::<super::Endpoint>()
        + v.additional_endpoints
            .iter()
            .map(|v| 2 * (v.input_clusters.capacity() + v.output_clusters.capacity()))
            .sum::<usize>()
        + 1024
        + v.identity_bytes
            .values()
            .map(|v| 128 + v.capacity())
            .sum::<usize>()
}
fn reports(values: &Vec<Report>) -> usize {
    values.capacity() * std::mem::size_of::<Report>()
        + values
            .iter()
            .map(|v| v.ieee.capacity() + crate::app::scheduling::value_cost(&v.value))
            .sum::<usize>()
}
fn identity(v: &crate::model::CoordinatorIdentity) -> usize {
    v.coordinator_ieee.capacity() + v.extended_pan_id.capacity()
}
fn event_cost(event: &Event) -> usize {
    std::mem::size_of::<Queued>()
        + 256
        + match event {
            Event::TopologyPage { page, .. } => page.owned_bytes(),
            Event::ClusterCommand {
                command, response, ..
            } => command.owned_bytes() + if response.is_some() { 128 } else { 0 },
            Event::Device {
                descriptor: v,
                reports: r,
                ..
            } => descriptor(v) + reports(r),
            Event::Reports { reports: r, .. } => reports(r),
            Event::InterviewFailed { ieee, .. }
            | Event::Left { ieee, .. }
            | Event::Rejoined { ieee, .. }
            | Event::Heard { ieee, .. }
            | Event::Undelivered { ieee, .. }
            | Event::TimeRequested { ieee, .. } => ieee.capacity(),
            Event::InventoryPage {
                devices,
                reports: r,
                ..
            } => descriptors(devices) + reports(r),
            Event::Online {
                firmware,
                devices,
                reports: r,
                ..
            } => firmware.capacity() + descriptors(devices) + reports(r),
            Event::Completed {
                reports: r, result, ..
            } => reports(r) + crate::app::scheduling::value_cost(result),
            Event::Identity { identity: v, .. } => identity(v),
            // Validated image metadata, a terminal result with bounded strings, staged image
            // provenance or one check's per-device findings.
            Event::Ota { update, .. } => update.cost(),
            Event::StartInspection { verdict, .. } => verdict.cost(),
            Event::CheckpointCaptured { result, .. } => crate::coordinator_checkpoint::cost(result),
            Event::Progress { progress, .. } => progress.stage.capacity(),
            Event::Failed { message, .. } => message.capacity(),
            Event::AttachProgress { .. }
            | Event::Offline { .. }
            | Event::Overloaded { .. }
            | Event::InputLost { .. }
            | Event::NetworkChanged { .. }
            | Event::Started { .. }
            | Event::Transmitted { .. }
            | Event::Expired { .. } => 0,
        }
}
pub(crate) fn reply_cost(reply: &Reply) -> usize {
    std::mem::size_of::<Reply>()
        + 256
        + match reply {
            Reply::RadioState {
                coordinator_ieee,
                identity,
                firmware,
                ..
            } => {
                coordinator_ieee.capacity()
                    + firmware.capacity()
                    + identity.as_ref().map_or(0, |i| {
                        i.coordinator_ieee.capacity() + i.extended_pan_id.capacity()
                    })
            }
            Reply::RestoreStatus { .. } => 0,
            Reply::Backup { bytes, .. } => bytes.capacity(),
            Reply::TopologyPage { page, .. } => page.owned_bytes(),
            Reply::ClusterCommand { command, .. } => command.owned_bytes(),
            Reply::Reports { reports: r, .. } => reports(r),
            Reply::Hello {
                firmware,
                identity: v,
                ..
            } => firmware.capacity() + identity(v),
            Reply::Inventory {
                devices,
                reports: r,
                ..
            } => descriptors(devices) + reports(r),
            Reply::Completed {
                reports: r, result, ..
            } => reports(r) + crate::app::scheduling::value_cost(result),
            Reply::Failed { message, .. } => message.capacity(),
            Reply::Subscribed | Reply::Pong | Reply::RadioPower { .. } => 0,
        }
}

/// Event names for verbose network logging; payloads are never logged.
fn kind(event: &Event) -> &'static str {
    match event {
        Event::Reports { .. } => "reports",
        Event::Device { .. } => "device",
        Event::InterviewFailed { .. } => "interview_failed",
        Event::Left { .. } => "left",
        Event::Rejoined { .. } => "rejoined",
        Event::Heard { .. } => "heard",
        Event::Undelivered { .. } => "undelivered",
        Event::TimeRequested { .. } => "time_requested",
        Event::Online { .. } => "online",
        Event::Offline { .. } => "offline",
        Event::Started { .. } => "started",
        Event::Transmitted { .. } => "transmitted",
        Event::Progress { .. } => "progress",
        Event::InventoryPage { .. } => "inventory_page",
        Event::ClusterCommand { .. } => "cluster_command",
        _ => "other",
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;
    fn telemetry(size: usize) -> Event {
        Event::Reports {
            network: Uuid::nil(),
            reports: vec![Report {
                ieee: "0x00124b0000000001".into(),
                endpoint: 1,
                cluster: 6,
                attribute: 0,
                value: serde_json::Value::String("x".repeat(size)),
            }],
            link: Default::default(),
        }
    }
    #[tokio::test]
    async fn lost_input_is_reported_once_while_the_link_stays_up() {
        let (hub, mut incoming) = channel();
        let sender = hub.network();
        let network = Uuid::new_v4();
        // Nothing lost, nothing reported.
        sender.report_loss(network);
        sender.mark_loss();
        sender.report_loss(network);
        sender.report_loss(network);
        assert!(
            matches!(incoming.recv().await.unwrap().event, Event::InputLost { network: n } if n == network)
        );
        assert!(incoming.try_recv().is_err());
        // Reported loss is not reported again when the link ends.
        sender
            .send(Event::Offline {
                network,
                diagnostic: crate::model::CoordinatorDiagnostic::ConnectionLost,
            })
            .await
            .unwrap();
        assert!(matches!(
            incoming.recv().await.unwrap().event,
            Event::Offline { .. }
        ));
        // A queue that cannot take the report keeps the loss for the link's end.
        let full = hub.network();
        while full.try_send(telemetry(0)).is_ok() {}
        let heard = || Event::Heard {
            network,
            ieee: "0x00124b0000000001".into(),
            link: Default::default(),
        };
        while full.try_send(heard()).is_ok() {}
        full.mark_loss();
        full.report_loss(network);
        assert!(full.lost.load(Ordering::Relaxed));
        drop(incoming);
        // The receiver is gone: a closed channel is its own error.
        let error = full.send(telemetry(0)).await.unwrap_err();
        assert!(error.is::<Closed>(), "{error:#}");
    }
    #[tokio::test]
    async fn decoded_radio_queues_isolate_networks_preserve_control_and_release_owned_capacity() {
        let (hub, mut incoming) = channel();
        let first = hub.network();
        let second = hub.network();
        for _ in 0..4 {
            first.try_send(telemetry(64 * 1024)).unwrap();
        }
        assert!(first.try_send(telemetry(64 * 1024)).is_err());
        second.try_send(telemetry(64 * 1024)).unwrap();
        first
            .send(Event::Offline {
                network: Uuid::nil(),
                diagnostic: crate::model::CoordinatorDiagnostic::ConnectionLost,
            })
            .await
            .unwrap();
        for _ in 0..4 {
            drop(incoming.recv().await.unwrap());
        }
        let held = incoming.recv().await.unwrap();
        assert!(second.bytes.available_permits() < BYTES);
        assert!(matches!(
            incoming.recv().await.unwrap().event,
            Event::Overloaded { .. }
        ));
        assert_eq!(first.bytes.available_permits(), BYTES);
        drop(held);
        assert_eq!(second.bytes.available_permits(), BYTES);
        let id = Uuid::new_v4();
        assert!(
            first
                .send(Event::Completed {
                    network: Uuid::nil(),
                    id,
                    reports: vec![],
                    result: serde_json::Value::String("x".repeat(BYTES))
                })
                .await
                .is_err()
        );
        assert!(
            matches!(incoming.recv().await.unwrap().event, Event::Failed { id: got, uncertain: true, .. } if got == id)
        );
        for _ in 0..DATA_ITEMS {
            first.try_send(telemetry(0)).unwrap();
        }
        assert!(first.try_send(telemetry(0)).is_err());
        first
            .send(Event::Failed {
                id: Uuid::nil(),
                uncertain: true,
                message: "delivery unknown".into(),
                code: None,
            })
            .await
            .unwrap();
        drop(incoming);
        assert!(first.send(telemetry(0)).await.is_err());
        assert_eq!(first.bytes.available_permits(), BYTES);
    }
}
