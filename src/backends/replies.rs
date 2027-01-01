//! Replies to device frames (Default Responses, Poll Control check-in responses, OTA
//! answers, IAS enrolment, Tuya time and gateway-status answers, Time and Keep Alive reads)
//! leave through one bounded queue per coordinator session, served by one task. The frame
//! observer queues a reply and reads on; it never waits for a reply's delivery. A reply that
//! fails or times out is a counted, logged outcome and never ends the link. When the queue is
//! full the reply is dropped and counted.
use super::indication::{Outgoing, Response};
use anyhow::Result;
use futures_util::{StreamExt, stream::FuturesUnordered};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use tokio::{sync::mpsc, time::Instant};
/// Replies waiting to be sent. Each holds at most one small frame (or the gateway's receipt
/// for it) until its 5-second deadline, so the queue bounds both memory and how stale a
/// reply can get.
pub const QUEUED: usize = 16;
/// Replies sent at once, never more than the transport's own concurrency: a device that does
/// not acknowledge holds one of them until its deadline, not every reply behind it.
pub const SENDING: usize = 4;
/// How long after its frame arrived an indication's event and reply may take: queueing,
/// the gateway's receipt and transmission share it.
const DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);
#[derive(Default)]
struct Counters {
    failed: AtomicU64,
    dropped: AtomicU64,
}
/// The observer's end of the queue.
pub struct Sender {
    queue: mpsc::Sender<Outgoing>,
    counters: Arc<Counters>,
}
/// The reply sender's end of the queue.
pub struct Receiver {
    queue: mpsc::Receiver<Outgoing>,
    counters: Arc<Counters>,
}
pub fn queue() -> (Sender, Receiver) {
    let (sender, receiver) = mpsc::channel(QUEUED);
    let counters = Arc::new(Counters::default());
    (
        Sender {
            queue: sender,
            counters: counters.clone(),
        },
        Receiver {
            queue: receiver,
            counters,
        },
    )
}
impl Sender {
    /// Queue a reply; a full queue drops it, which is counted and logged.
    pub fn offer(&self, reply: Outgoing) {
        if self.queue.try_send(reply).is_ok() {
            return;
        }
        let dropped = self.counters.dropped.fetch_add(1, Ordering::Relaxed) + 1;
        let failed = self.counters.failed.load(Ordering::Relaxed);
        // The first drop and every hundredth one are warnings; a burst stays a few lines.
        if dropped == 1 || dropped.is_multiple_of(100) {
            tracing::warn!(
                dropped,
                failed,
                "device reply dropped: the reply queue is full"
            );
        } else {
            tracing::debug!(
                dropped,
                failed,
                "device reply dropped: the reply queue is full"
            );
        }
    }
    /// Replies that failed or timed out, and replies dropped by a full queue, since the session
    /// started.
    pub fn counts(&self) -> (u64, u64) {
        (
            self.counters.failed.load(Ordering::Relaxed),
            self.counters.dropped.load(Ordering::Relaxed),
        )
    }
}
/// How a session sends one reply frame.
pub trait Replier: Send + Sync {
    fn reply(
        &self,
        response: Response,
        expires: Instant,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
}
/// Send queued replies, at most `limit` (capped at [`SENDING`]) at a time, until every
/// sender is gone. Runs in one task for the session; no task is spawned per reply. Each
/// device's replies leave one at a time in the order its frames arrived, as its commands
/// take turns: a later reply waits behind an earlier one to the same device, while other
/// devices' replies use the free slots. At most [`QUEUED`] replies wait here.
pub async fn serve<R: Replier>(mut receiver: Receiver, replier: &R, limit: usize) {
    let limit = limit.clamp(1, SENDING);
    let mut sending = FuturesUnordered::new();
    // Devices with a reply in flight (at most `limit`), and replies taken from the queue that
    // have not started yet, oldest first.
    let mut busy: Vec<String> = Vec::with_capacity(limit);
    let mut held: std::collections::VecDeque<Outgoing> = std::collections::VecDeque::new();
    let mut open = true;
    loop {
        // The oldest held reply of each free device starts while slots are free; a device's
        // later reply cannot pass its earlier one, which is found first.
        while sending.len() < limit {
            let Some(index) = held
                .iter()
                .position(|reply| !busy.iter().any(|device| device == reply.ieee()))
            else {
                break;
            };
            let Some(reply) = held.remove(index) else {
                break;
            };
            busy.push(reply.ieee().to_owned());
            sending.push(attempt(replier, reply));
        }
        if !open && sending.is_empty() && held.is_empty() {
            break;
        }
        tokio::select! {
            Some((ieee, outcome)) = sending.next(), if !sending.is_empty() => {
                busy.retain(|device| *device != ieee);
                receiver.record(ieee, outcome);
            }
            reply = receiver.queue.recv(), if open && held.len() < QUEUED => match reply {
                Some(reply) => held.push_back(reply),
                None => open = false,
            },
        }
    }
}
/// One reply: wait for the gateway's receipt where the reply depends on it, then send the
/// frame. True when a frame was sent, false when none was due.
async fn attempt<R: Replier>(replier: &R, reply: Outgoing) -> (String, Result<bool>) {
    let ieee = reply.ieee().to_owned();
    let expires = reply.expires();
    let outcome = async {
        let Some(response) = reply.resolve().await? else {
            return Ok(false);
        };
        replier.reply(response, expires).await?;
        Ok(true)
    }
    .await;
    (ieee, outcome)
}
impl Receiver {
    fn record(&self, ieee: String, outcome: Result<bool>) {
        if let Err(error) = outcome {
            let failed = self.counters.failed.fetch_add(1, Ordering::Relaxed) + 1;
            let dropped = self.counters.dropped.load(Ordering::Relaxed);
            tracing::warn!(
                failed,
                dropped,
                device = %ieee,
                error = %format!("{error:#}"),
                "device reply not delivered"
            );
        }
    }
}
/// What the observer does after handing one indication to the gateway.
pub enum Next {
    Continue,
    /// The gateway stopped receiving this network's events: end the link.
    Close,
}
/// Hand a device indication's event to the gateway and queue the reply it asks for. Only a
/// closed event channel ends the link; an event the queue could not take within its bound
/// is lost input, reported while the link stays up.
pub async fn indication(
    indication: super::indication::Indication,
    events: &crate::radio::events::Sender,
    network: uuid::Uuid,
    replies: &Sender,
) -> Next {
    match indication.dispatch(events, Instant::now() + DEADLINE).await {
        Ok(Some(reply)) => replies.offer(reply),
        Ok(None) => {}
        Err(error) if error.is::<crate::radio::events::Closed>() => return Next::Close,
        Err(error) => {
            tracing::warn!(error = %format!("{error:#}"), "device indication not delivered");
            events.mark_loss();
        }
    }
    events.report_loss(network);
    Next::Continue
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{backends::zcl, radio::Event};
    use std::sync::Mutex;
    use tokio::time::Duration;
    /// A transport whose sends fail for one device and are recorded for the others; the
    /// failing device holds its send until the reply's deadline, like one that never
    /// acknowledges.
    #[derive(Default)]
    struct Line {
        sent: Mutex<Vec<(String, Vec<u8>)>>,
    }
    impl Replier for Line {
        async fn reply(&self, response: Response, expires: Instant) -> Result<()> {
            if response.ieee == SLEEPY {
                tokio::time::sleep_until(expires).await;
                anyhow::bail!("APS delivery failed");
            }
            self.sent
                .lock()
                .unwrap()
                .push((response.ieee, response.payload));
            Ok(())
        }
    }
    const SLEEPY: &str = "0x00124b0000000009";
    fn check_in(ieee: &str, sequence: u8) -> super::super::indication::Indication {
        super::super::indication::Indication::new(
            uuid::Uuid::nil(),
            ieee.into(),
            0x1234,
            1,
            super::super::indication::POLL_CONTROL,
            zcl::parse(&[0x09, sequence, 0x00]).unwrap(),
            true,
        )
        .unwrap()
        .unwrap()
    }
    #[tokio::test]
    async fn a_reply_that_is_never_acknowledged_holds_only_its_own_slot_and_is_counted() {
        let (hub, mut incoming) = crate::radio::events::channel();
        let events = hub.network();
        let (replies, receiver) = queue();
        let line = Line::default();
        let deadline = Instant::now() + Duration::from_millis(400);
        let sleepy = check_in(SLEEPY, 1)
            .dispatch(&events, deadline)
            .await
            .unwrap();
        replies.offer(sleepy.unwrap());
        for sequence in 2..6 {
            let other = check_in("0x00124b0000000001", sequence)
                .dispatch(&events, Instant::now() + Duration::from_secs(5))
                .await
                .unwrap();
            replies.offer(other.unwrap());
        }
        drop(replies);
        let began = Instant::now();
        serve(receiver, &line, 2).await;
        // The other device's replies went out while the sleepy one waited for its deadline.
        let sent = line.sent.lock().unwrap().clone();
        assert_eq!(
            sent.iter().map(|(_, p)| p[1]).collect::<Vec<_>>(),
            [2, 3, 4, 5]
        );
        assert!(began.elapsed() < Duration::from_secs(2));
        // Every check-in still reached the gateway.
        for _ in 0..5 {
            assert!(matches!(
                incoming.recv().await.unwrap().event,
                Event::ClusterCommand { .. }
            ));
        }
    }
    /// A transport that records the order replies leave in and holds the first reply to
    /// SLEEPY a little, as a device that acknowledges late.
    #[derive(Default)]
    struct Ordered {
        sent: Mutex<Vec<(String, u8)>>,
    }
    impl Replier for Ordered {
        async fn reply(&self, response: Response, _expires: Instant) -> Result<()> {
            if response.ieee == SLEEPY && response.payload[1] == 1 {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            self.sent
                .lock()
                .unwrap()
                .push((response.ieee, response.payload[1]));
            Ok(())
        }
    }
    #[tokio::test]
    async fn a_devices_replies_leave_in_order_while_other_devices_go_ahead() {
        let (hub, _incoming) = crate::radio::events::channel();
        let events = hub.network();
        let (replies, receiver) = queue();
        let deadline = Instant::now() + Duration::from_secs(5);
        for (ieee, sequence) in [(SLEEPY, 1), (SLEEPY, 2), ("0x00124b0000000001", 3)] {
            let reply = check_in(ieee, sequence)
                .dispatch(&events, deadline)
                .await
                .unwrap();
            replies.offer(reply.unwrap());
        }
        drop(replies);
        let line = Ordered::default();
        serve(receiver, &line, SENDING).await;
        // The other device's reply did not wait; SLEEPY's second reply waited for its first.
        assert_eq!(
            *line.sent.lock().unwrap(),
            [
                ("0x00124b0000000001".to_owned(), 3),
                (SLEEPY.to_owned(), 1),
                (SLEEPY.to_owned(), 2)
            ]
        );
    }
    #[tokio::test]
    async fn failed_and_dropped_replies_are_counted() {
        let (hub, _incoming) = crate::radio::events::channel();
        let events = hub.network();
        let (replies, receiver) = queue();
        let deadline = Instant::now() + Duration::from_millis(50);
        for sequence in 0..QUEUED as u8 + 3 {
            let reply = check_in(SLEEPY, sequence)
                .dispatch(&events, deadline)
                .await
                .unwrap();
            replies.offer(reply.unwrap());
        }
        assert_eq!(replies.counts(), (0, 3));
        let counters = replies.counters.clone();
        drop(replies);
        serve(receiver, &Line::default(), SENDING).await;
        assert_eq!(counters.failed.load(Ordering::Relaxed), QUEUED as u64);
    }
    #[tokio::test]
    async fn only_a_closed_event_channel_ends_the_link_and_lost_input_is_reported() {
        let (hub, mut incoming) = crate::radio::events::channel();
        let events = hub.network();
        let (replies, _receiver) = queue();
        let network = uuid::Uuid::new_v4();
        // Input lost earlier (say, an overflowed NCP) is reported with the next indication.
        events.mark_loss();
        assert!(matches!(
            indication(check_in(SLEEPY, 1), &events, network, &replies).await,
            Next::Continue
        ));
        assert!(matches!(
            incoming.recv().await.unwrap().event,
            Event::ClusterCommand { .. }
        ));
        assert!(
            matches!(incoming.recv().await.unwrap().event, Event::InputLost { network: n } if n == network)
        );
        assert_eq!(replies.counts(), (0, 0));
        drop(incoming);
        assert!(matches!(
            indication(check_in(SLEEPY, 2), &events, network, &replies).await,
            Next::Close
        ));
    }
}
