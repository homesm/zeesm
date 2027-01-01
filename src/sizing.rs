//! Shared pools sized from the gateway's load: one unit per running network, or per 250 loaded
//! devices when that is more, up to four units (the totals measured with 1,000 devices). They
//! grow when a network starts or devices join and shrink when it stops, without a restart.
//! More than four running networks share the four units' pools.
//!
//! A pool is a semaphore of permits (bytes or slots). Unused permits allocate nothing, so
//! sizing bounds the worst case under load; it does not change idle memory. Shrinking forgets
//! free permits only: work that holds permits keeps them, and the rest are forgotten as they
//! are returned, at the next resize or settle.
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tokio::sync::Semaphore;

/// Loaded devices that make one unit.
pub const DEVICES_PER_UNIT: usize = 250;
/// The most units the pools grow to.
pub const MAX_UNITS: usize = 4;

pub struct Pool {
    semaphore: Arc<Semaphore>,
    unit: usize,
    /// Current size and permits still to forget from an earlier shrink.
    state: Mutex<(usize, usize)>,
}
impl Pool {
    fn new(unit: usize, units: usize) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(unit * units)),
            unit,
            state: Mutex::new((unit * units, 0)),
        }
    }
    pub fn semaphore(&self) -> Arc<Semaphore> {
        self.semaphore.clone()
    }
    /// The pool's size: permits available plus permits held by work.
    pub fn size(&self) -> usize {
        self.state.lock().unwrap().0
    }
    /// Returns whether permits are still owed.
    fn resize(&self, units: usize) -> bool {
        let mut state = self.state.lock().unwrap();
        let (size, owed) = &mut *state;
        let target = self.unit * units;
        if target >= *size {
            // Permits still owed from an earlier shrink cancel growth first.
            let growth = target - *size;
            let cancelled = growth.min(*owed);
            *owed -= cancelled;
            self.semaphore.add_permits(growth - cancelled);
        } else {
            *owed += *size - target;
        }
        *size = target;
        *owed -= self.semaphore.forget_permits(*owed);
        *owed > 0
    }
    /// Returns whether permits are still owed.
    fn settle(&self) -> bool {
        let mut state = self.state.lock().unwrap();
        state.1 -= self.semaphore.forget_permits(state.1);
        state.1 > 0
    }
}
/// The load-sized pools of one gateway.
pub struct Sizing {
    units: AtomicUsize,
    /// Set while a shrink still owes permits that work holds.
    owing: AtomicBool,
    /// Bytes of requests queued for the application actor.
    pub admission: Pool,
    /// Bytes of retained snapshots and MQTT publications.
    pub outbound: Pool,
    /// WebSocket streams.
    pub streams: Pool,
    /// HTTP requests in progress.
    pub requests: Pool,
    /// Open HTTP connections.
    pub connections: Pool,
}
impl Sizing {
    pub fn new(units: usize) -> Arc<Self> {
        let units = units.clamp(1, MAX_UNITS);
        Arc::new(Self {
            units: AtomicUsize::new(units),
            owing: AtomicBool::new(false),
            admission: Pool::new(2 * 1024 * 1024, units),
            outbound: Pool::new(4 * 1024 * 1024, units),
            streams: Pool::new(8, units),
            requests: Pool::new(16, units),
            connections: Pool::new(16, units),
        })
    }
    /// Units for `running` networks and `devices` loaded devices.
    pub fn units_for(&self, running: usize, devices: usize) -> usize {
        running
            .max(devices.div_ceil(DEVICES_PER_UNIT))
            .clamp(1, MAX_UNITS)
    }
    pub fn units(&self) -> usize {
        self.units.load(Ordering::Relaxed)
    }
    /// Resize every pool to `units`; returns whether that changed anything.
    pub fn resize(&self, units: usize) -> bool {
        let units = units.clamp(1, MAX_UNITS);
        if self.units.swap(units, Ordering::Relaxed) == units {
            self.settle();
            return false;
        }
        let mut owing = false;
        for pool in self.pools() {
            owing |= pool.resize(units);
        }
        self.owing.store(owing, Ordering::Relaxed);
        true
    }
    /// Forget permits a shrink still owes that have been returned since. Cheap when none
    /// are owed, so the actor calls it after every message.
    pub fn settle(&self) {
        if !self.owing.load(Ordering::Relaxed) {
            return;
        }
        let mut owing = false;
        for pool in self.pools() {
            owing |= pool.settle();
        }
        self.owing.store(owing, Ordering::Relaxed);
    }
    fn pools(&self) -> [&Pool; 5] {
        [
            &self.admission,
            &self.outbound,
            &self.streams,
            &self.requests,
            &self.connections,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pools_follow_the_load_and_shrink_only_by_free_permits() {
        let sizing = Sizing::new(1);
        assert_eq!(sizing.units_for(0, 0), 1);
        assert_eq!(sizing.units_for(2, 10), 2);
        assert_eq!(
            sizing.units_for(1, 1000),
            4,
            "a large network counts by its devices"
        );
        assert_eq!(sizing.units_for(9, 0), 4, "more networks share four units");
        let streams = sizing.streams.semaphore();
        assert_eq!(streams.available_permits(), 8);
        assert!(sizing.resize(3));
        assert_eq!(streams.available_permits(), 24);
        // Work holding permits keeps them through a shrink; they are forgotten on return.
        let held = streams.clone().try_acquire_many_owned(20).unwrap();
        assert!(sizing.resize(1));
        assert_eq!(sizing.streams.size(), 8);
        assert_eq!(streams.available_permits(), 0);
        drop(held);
        assert_eq!(streams.available_permits(), 20);
        sizing.settle();
        assert_eq!(streams.available_permits(), 8);
        // Growth first cancels what a shrink still owes.
        let held = streams.clone().try_acquire_many_owned(8).unwrap();
        assert!(sizing.resize(2));
        assert!(sizing.resize(1));
        drop(held);
        assert!(!sizing.resize(1));
        assert_eq!(streams.available_permits(), 8);
        let large = Sizing::new(9);
        assert_eq!(large.units(), MAX_UNITS);
        assert_eq!(large.outbound.size(), MAX_UNITS * 4 * 1024 * 1024);
        assert!(!large.resize(9), "four units at most");
    }
}
