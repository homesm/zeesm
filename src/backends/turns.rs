//! Turns for radio exchanges: exchanges with different devices overlap up to the transport's
//! limit, while each device takes one exchange at a time so its requests stay in order and a
//! device that does not answer delays only its own exchanges.
use super::protocol::Failure;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use tokio::{
    sync::{OwnedMutexGuard, Semaphore, SemaphorePermit},
    time::Instant,
};

type Locks = Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<()>>>>;

pub struct Turns {
    slots: Semaphore,
    #[cfg_attr(
        not(any(feature = "radio-ezsp", feature = "radio-espzb", feature = "radio-zhs")),
        expect(dead_code, reason = "only Touchlink drivers take every slot")
    )]
    limit: u32,
    /// One lock per device with an exchange in flight or waiting; removed once unused.
    devices: Locks,
}
impl Turns {
    pub fn new(limit: usize) -> Self {
        Self {
            slots: Semaphore::new(limit.max(1)),
            limit: limit.max(1) as u32,
            devices: Mutex::new(BTreeMap::new()),
        }
    }
    /// Every slot, once the exchanges in flight finished: nothing else goes on the air while
    /// it is held (Touchlink leaves the network's channel). Refused when `expires` passes
    /// first.
    #[cfg(any(feature = "radio-ezsp", feature = "radio-espzb", feature = "radio-zhs"))]
    pub async fn exclusive(&self, expires: Instant) -> Result<SemaphorePermit<'_>, Failure> {
        tokio::time::timeout_at(expires, self.slots.acquire_many(self.limit))
            .await
            .map_err(|_| Failure::rejected("other exchanges did not finish before the deadline"))?
            .map_err(Failure::rejected)
    }
    /// Wait for `ieee`'s turn (none for a broadcast) and a free slot; refused once
    /// `expires` passes first, before anything was sent.
    pub async fn take(&self, ieee: Option<&str>, expires: Instant) -> Result<Turn<'_>, Failure> {
        let device = match ieee {
            Some(ieee) => {
                let lock = self
                    .devices
                    .lock()
                    .unwrap()
                    .entry(ieee.to_owned())
                    .or_default()
                    .clone();
                let mut turn = DeviceTurn {
                    ieee: ieee.to_owned(),
                    guard: None,
                    devices: &self.devices,
                };
                // The pending lock keeps its table entry while it waits.
                turn.guard = Some(
                    tokio::time::timeout_at(expires, lock.lock_owned())
                        .await
                        .map_err(Failure::rejected)?,
                );
                Some(turn)
            }
            None => None,
        };
        let slot = tokio::time::timeout_at(expires, self.slots.acquire())
            .await
            .map_err(Failure::rejected)?
            .map_err(Failure::rejected)?;
        Ok(Turn {
            _slot: slot,
            _device: device,
        })
    }
}
/// An exchange's slot and, for a device, its turn; both end when it is dropped.
pub struct Turn<'a> {
    _slot: SemaphorePermit<'a>,
    _device: Option<DeviceTurn<'a>>,
}
struct DeviceTurn<'a> {
    ieee: String,
    guard: Option<OwnedMutexGuard<()>>,
    devices: &'a Locks,
}
impl Drop for DeviceTurn<'_> {
    fn drop(&mut self) {
        drop(self.guard.take());
        let mut devices = self.devices.lock().unwrap();
        // Only the table still refers to a lock nobody holds or waits for.
        if devices
            .get(&self.ieee)
            .is_some_and(|lock| Arc::strong_count(lock) == 1)
        {
            devices.remove(&self.ieee);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    fn soon() -> Instant {
        Instant::now() + Duration::from_millis(50)
    }
    #[tokio::test]
    async fn devices_overlap_up_to_the_limit_and_each_takes_one_turn_at_a_time() {
        let turns = Turns::new(2);
        let a = turns.take(Some("a"), soon()).await.unwrap();
        let b = turns.take(Some("b"), soon()).await.unwrap();
        // A third device waits for a slot, and a second exchange with "a" for its turn.
        assert!(turns.take(Some("c"), soon()).await.is_err());
        assert!(turns.take(None, soon()).await.is_err());
        drop(b);
        let c = turns.take(Some("c"), soon()).await.unwrap();
        assert!(turns.take(Some("a"), soon()).await.is_err());
        drop(a);
        drop(c);
        let again = turns.take(Some("a"), soon()).await.unwrap();
        drop(again);
        // Every lock is gone once nobody holds or waits for it, including after a wait
        // that ran out of time.
        assert!(turns.devices.lock().unwrap().is_empty());
    }
    #[cfg(any(feature = "radio-ezsp", feature = "radio-espzb", feature = "radio-zhs"))]
    #[tokio::test]
    async fn an_exclusive_turn_waits_for_exchanges_and_holds_off_new_ones() {
        let turns = Turns::new(3);
        let a = turns.take(Some("a"), soon()).await.unwrap();
        // An exchange in flight keeps the exclusive turn waiting until its deadline.
        assert!(turns.exclusive(soon()).await.is_err());
        drop(a);
        let exclusive = turns.exclusive(soon()).await.unwrap();
        assert!(turns.take(Some("b"), soon()).await.is_err());
        assert!(turns.take(None, soon()).await.is_err());
        drop(exclusive);
        assert!(turns.take(Some("b"), soon()).await.is_ok());
    }
    #[tokio::test]
    async fn a_waiting_exchange_gets_the_device_once_the_holder_finishes() {
        let turns = Arc::new(Turns::new(4));
        let first = turns.take(Some("a"), soon()).await.unwrap();
        let waiting = {
            let turns = turns.clone();
            tokio::spawn(async move {
                let expires = Instant::now() + Duration::from_secs(5);
                turns.take(Some("a"), expires).await.map(drop).is_ok()
            })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(turns.devices.lock().unwrap().len(), 1);
        drop(first);
        assert!(waiting.await.unwrap());
        assert!(turns.devices.lock().unwrap().is_empty());
        assert_eq!(turns.slots.available_permits(), 4);
    }
}
