//! Round-robin independent devices while preserving physical-device FIFO and network barriers.
use super::Command;
use std::collections::{BTreeSet, VecDeque};
use tokio::sync::mpsc;

/// Commands a network's radio is executing: devices with a command in flight, how many run,
/// and whether a command without a device (a barrier) runs alone.
pub(crate) struct Busy {
    devices: BTreeSet<String>,
    running: usize,
    alone: bool,
    limit: usize,
}
impl Busy {
    /// At most `limit` commands at once (at least one).
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            devices: BTreeSet::new(),
            running: 0,
            alone: false,
            limit: limit.max(1),
        }
    }
    /// Whether another command may start now.
    pub(crate) fn open(&self) -> bool {
        !self.alone && self.running < self.limit
    }
    pub(crate) fn idle(&self) -> bool {
        self.running == 0
    }
    fn free(&self, ieee: &str) -> bool {
        self.open() && !self.devices.contains(ieee)
    }
}
// Native backends start and finish commands; the coordinator emulator takes one at a time.
#[cfg_attr(
    not(any(
        feature = "radio-znp",
        feature = "radio-xbee",
        feature = "radio-deconz",
        feature = "radio-ezsp",
        feature = "radio-espzb",
        feature = "radio-zhs"
    )),
    allow(dead_code)
)]
impl Busy {
    pub(crate) fn start(&mut self, command: &Command) {
        self.running += 1;
        match &command.ieee {
            Some(ieee) => {
                self.devices.insert(ieee.clone());
            }
            None => self.alone = true,
        }
    }
    /// A command of `device` (none for a barrier) finished.
    pub(crate) fn finish(&mut self, device: Option<String>) {
        self.running = self.running.saturating_sub(1);
        match device {
            Some(ieee) => {
                self.devices.remove(&ieee);
            }
            None => self.alone = false,
        }
    }
}

pub(crate) struct Queue {
    input: mpsc::Receiver<Command>,
    pending: VecDeque<Command>,
    turns: VecDeque<String>,
}
impl Queue {
    pub(crate) fn new(input: mpsc::Receiver<Command>) -> Self {
        Self {
            input,
            pending: VecDeque::new(),
            turns: VecDeque::new(),
        }
    }
    pub(crate) fn is_closed(&self) -> bool {
        self.input.is_closed() && self.pending.is_empty()
    }
    /// The next command for a radio that runs one command at a time.
    pub(crate) async fn recv(&mut self) -> Option<Command> {
        self.next_ready(&Busy::new(1)).await
    }
    /// The next command that may start beside the commands in `busy`: a device without a
    /// command in flight, in round-robin order, or a barrier once nothing runs. Waits while
    /// nothing may start; `None` once the input is closed and nothing is pending.
    /// Cancelling the wait loses no command.
    pub(crate) async fn next_ready(&mut self, busy: &Busy) -> Option<Command> {
        loop {
            // Admission reservations bound the combined receiver, pending and in-flight set.
            while self.pending.len() < 128 {
                match self.input.try_recv() {
                    Ok(command) => self.pending.push_back(command),
                    Err(_) => break,
                }
            }
            if let Some(command) = self.take(busy) {
                tracing::debug!(operation = %command.id, action = %command.request.action, device = ?command.ieee, endpoint = ?command.endpoint, queued = self.pending.len(), "coordinator command dequeued");
                return Some(command);
            }
            if self.pending.len() >= 128 {
                std::future::pending::<()>().await;
            }
            match self.input.recv().await {
                Some(command) => self.pending.push_back(command),
                None if self.pending.is_empty() => return None,
                // Pending commands wait for a running one to finish.
                None => std::future::pending::<()>().await,
            }
        }
    }
    fn take(&mut self, busy: &Busy) -> Option<Command> {
        let prefix = self
            .pending
            .iter()
            .position(|c| c.ieee.is_none())
            .unwrap_or(self.pending.len());
        if prefix == 0 {
            if self.pending.is_empty() || !busy.idle() {
                return None;
            }
            self.turns.clear();
            return self.pending.pop_front();
        }
        self.turns.retain(|ieee| {
            self.pending
                .iter()
                .take(prefix)
                .any(|c| c.ieee.as_ref() == Some(ieee))
        });
        for command in self.pending.iter().take(prefix) {
            let ieee = command.ieee.as_ref().unwrap();
            if !self.turns.contains(ieee) {
                self.turns.push_back(ieee.clone());
            }
        }
        // The first device in the ring without a command in flight.
        let turn = self.turns.iter().position(|ieee| busy.free(ieee))?;
        let ieee = self.turns.remove(turn).unwrap();
        let at = self
            .pending
            .iter()
            .take(prefix)
            .position(|c| c.ieee.as_ref() == Some(&ieee))
            .unwrap();
        let command = self.pending.remove(at);
        // Append this device behind the others. Newly arriving devices join that same ring.
        if self
            .pending
            .iter()
            .take(prefix - 1)
            .any(|c| c.ieee.as_ref() == Some(&ieee))
        {
            self.turns.push_back(ieee);
        }
        command
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{OperationRequest, Target};
    use uuid::Uuid;
    fn command(id: u128, ieee: Option<&str>, endpoint: u8) -> Command {
        Command {
            _reservation: None,
            id: Uuid::from_u128(id),
            ieee: ieee.map(String::from),
            endpoint: Some(endpoint),
            address: None,
            deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(10),
            request: OperationRequest {
                request_id: Uuid::from_u128(id),
                admit_before: String::new(),
                target: Target {
                    kind: "component".into(),
                    id: id.to_string(),
                },
                action: "device.read".into(),
                arguments: serde_json::json!({}),
                timeout_ms: 10000,
                expected_revision: None,
                confirm_within_ms: None,
            },
        }
    }
    #[tokio::test]
    async fn round_robin_preserves_endpoint_fifo_barriers_and_late_arrivals() {
        let (tx, rx) = mpsc::channel(128);
        let mut queue = Queue::new(rx);
        for (id, ieee, endpoint) in [
            (1, Some("a"), 1),
            (2, Some("a"), 2),
            (3, Some("b"), 1),
            (4, Some("b"), 2),
            (5, Some("c"), 1),
            (6, None, 1),
            (7, Some("a"), 1),
        ] {
            tx.send(command(id, ieee, endpoint)).await.unwrap();
        }
        for id in [1, 3, 5, 2, 4, 6, 7] {
            assert_eq!(queue.recv().await.unwrap().id.as_u128(), id);
        }
        tx.send(command(8, Some("a"), 1)).await.unwrap();
        tx.send(command(9, Some("a"), 1)).await.unwrap();
        tx.send(command(10, Some("b"), 1)).await.unwrap();
        assert_eq!(queue.recv().await.unwrap().id.as_u128(), 8);
        tx.send(command(11, Some("c"), 1)).await.unwrap();
        tx.send(command(12, Some("a"), 2)).await.unwrap();
        for id in [10, 9, 11, 12] {
            assert_eq!(queue.recv().await.unwrap().id.as_u128(), id);
        }
        // Cancelling an empty receive does not consume the next arrival.
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(1), queue.recv())
                .await
                .is_err()
        );
        tx.send(command(13, Some("b"), 1)).await.unwrap();
        drop(tx);
        assert_eq!(queue.recv().await.unwrap().id.as_u128(), 13);
        assert!(queue.recv().await.is_none());
        assert!(queue.is_closed());
    }
    #[tokio::test]
    async fn devices_in_flight_and_barriers_wait_while_other_devices_start() {
        let (tx, rx) = mpsc::channel(128);
        let mut queue = Queue::new(rx);
        for (id, ieee) in [
            (1, Some("a")),
            (2, Some("a")),
            (3, Some("b")),
            (4, Some("c")),
            (5, None),
            (6, Some("d")),
        ] {
            tx.send(command(id, ieee, 1)).await.unwrap();
        }
        let mut busy = Busy::new(2);
        async fn next(queue: &mut Queue, busy: &mut Busy) -> Option<u128> {
            let command =
                tokio::time::timeout(std::time::Duration::from_millis(5), queue.next_ready(busy))
                    .await
                    .ok()??;
            busy.start(&command);
            Some(command.id.as_u128())
        }
        assert_eq!(next(&mut queue, &mut busy).await, Some(1));
        // "a" has a command in flight, so its second waits and "b" starts.
        assert_eq!(next(&mut queue, &mut busy).await, Some(3));
        // Two commands run: the limit.
        assert_eq!(next(&mut queue, &mut busy).await, None);
        busy.finish(Some("a".into()));
        assert_eq!(next(&mut queue, &mut busy).await, Some(4));
        busy.finish(Some("b".into()));
        assert_eq!(next(&mut queue, &mut busy).await, Some(2));
        // The barrier waits for "c" and "a"; "d", queued behind it, does not pass it.
        assert_eq!(next(&mut queue, &mut busy).await, None);
        busy.finish(Some("c".into()));
        assert_eq!(next(&mut queue, &mut busy).await, None);
        busy.finish(Some("a".into()));
        assert_eq!(next(&mut queue, &mut busy).await, Some(5));
        // The barrier runs alone.
        assert!(!busy.open());
        assert_eq!(next(&mut queue, &mut busy).await, None);
        busy.finish(None);
        assert_eq!(next(&mut queue, &mut busy).await, Some(6));
        drop(tx);
        busy.finish(Some("d".into()));
        assert!(queue.next_ready(&busy).await.is_none());
    }
}
