//! The devices a coordinator session interviews or reads again, queued for the session's one
//! interview task and bounded by the network's device limit.
//!
//! A device the frame observer places in the session's table needs its job queued, so the
//! observer takes a queue slot before it places one. When the queue is full the device is
//! not placed: the deferral is counted and logged, and the device is taken up again when it
//! is heard next (its next announcement, or its next frame from an address the session does
//! not track). The link stays up. Only a closed queue ends it: the interview task stops only
//! once the gateway stopped receiving the network's events.
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::mpsc;
/// Short address, IEEE address, whether the device joined (an announcement), and whether only
/// its values are read again (a known device with its stored description).
pub type Job = (u16, String, bool, bool);
/// What the observer may do with a device that needs a job.
pub enum Slot<'a> {
    /// Room for one job: place the device and send its job through the permit.
    Free(mpsc::Permit<'a, Job>),
    /// The queue is full: leave the device unplaced and [`Queue::defer`] it.
    Full,
    /// The interview task ended: end the link.
    Closed,
}
pub struct Queue {
    jobs: mpsc::Sender<Job>,
    deferred: AtomicU64,
}
impl Queue {
    /// A queue of at most `limit` jobs, and the interview task's end of it.
    pub fn new(limit: usize) -> (Self, mpsc::Receiver<Job>) {
        let (jobs, pending) = mpsc::channel(limit);
        (
            Self {
                jobs,
                deferred: AtomicU64::new(0),
            },
            pending,
        )
    }
    /// A sender for the session's address recovery, which waits for room instead.
    pub fn sender(&self) -> mpsc::Sender<Job> {
        self.jobs.clone()
    }
    pub fn slot(&self) -> Slot<'_> {
        match self.jobs.try_reserve() {
            Ok(permit) => Slot::Free(permit),
            Err(mpsc::error::TrySendError::Full(())) => Slot::Full,
            Err(mpsc::error::TrySendError::Closed(())) => Slot::Closed,
        }
    }
    /// Counts and logs a device left unplaced because the queue was full.
    pub fn defer(&self, ieee: &str) {
        let deferred = self.deferred.fetch_add(1, Ordering::Relaxed) + 1;
        // The first deferral and every hundredth one are warnings; a storm stays a few lines.
        if deferred == 1 || deferred.is_multiple_of(100) {
            tracing::warn!(
                deferred,
                device = %ieee,
                "device interview deferred until it is heard again: the interview queue is full"
            );
        } else {
            tracing::debug!(
                deferred,
                device = %ieee,
                "device interview deferred until it is heard again: the interview queue is full"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// A device that finds the queue full is deferred and counted, not queued; once the
    /// interview task took a job, the next hearing finds room; a queue whose task ended is
    /// closed.
    #[tokio::test]
    async fn a_full_queue_defers_a_device_until_it_is_heard_again() {
        let (queue, mut pending) = Queue::new(1);
        let Slot::Free(permit) = queue.slot() else {
            panic!("an empty queue has room");
        };
        permit.send((0x1234, "0x00124b0000000001".into(), true, false));
        assert!(matches!(queue.slot(), Slot::Full));
        queue.defer("0x00124b0000000002");
        assert_eq!(queue.deferred.load(Ordering::Relaxed), 1);
        assert_eq!(pending.recv().await.unwrap().0, 0x1234);
        let Slot::Free(permit) = queue.slot() else {
            panic!("the queue has room again");
        };
        permit.send((0x5678, "0x00124b0000000002".into(), true, false));
        assert_eq!(pending.recv().await.unwrap().0, 0x5678);
        drop(pending);
        assert!(matches!(queue.slot(), Slot::Closed));
        assert_eq!(queue.deferred.load(Ordering::Relaxed), 1);
    }
}
