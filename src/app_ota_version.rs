//! The image a device's OTA Upgrade client runs, read for a caller that asks
//! ([`Action::ReadOtaVersion`]) when zeesm does not know it. zeesm learns it from the device's
//! own Query Next Image, a firmware check's read of its OTA client attributes, or such a read,
//! and publishes it in [`App::ota_identities`]. Nothing is read unless a caller asks.
//!
//! A device that stays awake (on mains power, or a router) is read once its network runs. One
//! that sleeps (an end device on batteries, [`crate::device_signal::sleepy`]) is read when it is
//! next heard: right after it sent a frame it is awake, and its parent holds a request for it
//! only briefly. A read the device did not answer is tried again the next time it is heard, at
//! most [`ATTEMPTS`] reads per device in a run. Reads go one device at a time per network through
//! the ordinary radio queue, each bounded as a firmware check's, and only while the device has
//! not left; nothing is polled. A device that never answers is known once it asks for an image
//! by itself or a firmware check reads it.
use super::*;
use std::collections::BTreeSet;

/// Reads of one device in a run, at most.
pub(super) const ATTEMPTS: u8 = 3;
/// A device heard longer ago than this sleeps again when its read's turn comes (a parent holds a
/// frame for a sleeping child for about 7.7 s): it waits for its next frame, and the read is not
/// counted.
const AWAKE: std::time::Duration = std::time::Duration::from_secs(7);

/// A device asked for in this run.
struct Asking {
    /// It sleeps: it is read when it is heard.
    sleepy: bool,
    /// The reads sent to it.
    sent: u8,
}

/// The version reads callers asked for; each holds at most one entry per registered device.
#[derive(Default)]
pub(super) struct Reads {
    /// Reads waiting for their turn or for their network to run, in order: the device, and when
    /// it was heard for one that waited for a frame.
    due: VecDeque<(Uuid, Option<tokio::time::Instant>)>,
    /// Devices whose read waits for their next frame.
    unheard: BTreeSet<Uuid>,
    /// Every device asked for in this run: none is asked for twice.
    asked: BTreeMap<Uuid, Asking>,
    /// The read in flight on each network, by its radio command: the network and the device.
    flying: BTreeMap<Uuid, (Uuid, Uuid)>,
}

/// What became of a request for a device's read.
#[derive(Debug, PartialEq)]
enum Asked {
    /// It is read once its network runs.
    Queued,
    /// It sleeps: it is read when it is next heard.
    WhenHeard,
    /// The device was asked for before in this run.
    Before,
    /// As many devices are asked for as may be registered.
    Full,
}

impl Reads {
    /// Asks for a device's read, once in a run; `registered` tells the devices that still count
    /// against `limit`.
    fn ask(
        &mut self,
        resource: Uuid,
        sleepy: bool,
        limit: usize,
        registered: impl Fn(&Uuid) -> bool,
    ) -> Asked {
        if self.asked.contains_key(&resource) {
            return Asked::Before;
        }
        if self.asked.len() >= limit {
            self.asked.retain(|id, _| registered(id));
            if self.asked.len() >= limit {
                return Asked::Full;
            }
        }
        self.asked.insert(resource, Asking { sleepy, sent: 0 });
        if sleepy {
            self.unheard.insert(resource);
            Asked::WhenHeard
        } else {
            self.due.push_back((resource, None));
            Asked::Queued
        }
    }

    /// The device sent a frame: a read waiting for it is due, first, while it is awake.
    fn heard(&mut self, resource: Uuid, at: tokio::time::Instant) -> bool {
        if !self.unheard.remove(&resource) {
            return false;
        }
        self.due.push_front((resource, Some(at)));
        true
    }

    fn flying_on(&self, network: Uuid) -> bool {
        self.flying.values().any(|(n, _)| *n == network)
    }

    /// Takes the first due device for which `ready` holds. One heard so long ago that it sleeps
    /// again waits for its next frame instead.
    fn take(&mut self, now: tokio::time::Instant, ready: impl Fn(Uuid) -> bool) -> Option<Uuid> {
        loop {
            let index = self.due.iter().position(|(id, _)| ready(*id))?;
            let (resource, heard) = self.due.remove(index)?;
            if heard.is_some_and(|at| now.saturating_duration_since(at) > AWAKE) {
                self.unheard.insert(resource);
                continue;
            }
            return Some(resource);
        }
    }

    /// A read went out.
    fn sent(&mut self, command: Uuid, network: Uuid, resource: Uuid) {
        self.flying.insert(command, (network, resource));
        if let Some(asking) = self.asked.get_mut(&resource) {
            asking.sent = asking.sent.saturating_add(1);
        }
    }

    /// A read that ended, with its network and device.
    fn landed(&mut self, command: Uuid) -> Option<(Uuid, Uuid)> {
        self.flying.remove(&command)
    }

    /// The device did not answer its read: it is read again when it is next heard, unless it was
    /// read [`ATTEMPTS`] times.
    fn unanswered(&mut self, resource: Uuid) {
        if self.asked.get(&resource).is_some_and(|a| a.sent < ATTEMPTS) {
            self.unheard.insert(resource);
        }
    }

    /// The radio of `network` stopped: its reads in flight were not answered and are not
    /// counted; each waits again as it did before it was sent.
    fn stopped(&mut self, network: Uuid) {
        let mut back = vec![];
        self.flying.retain(|_, (n, resource)| {
            let keep = *n != network;
            if !keep {
                back.push(*resource);
            }
            keep
        });
        for resource in back.into_iter().rev() {
            let Some(asking) = self.asked.get_mut(&resource) else {
                continue;
            };
            asking.sent = asking.sent.saturating_sub(1);
            if asking.sleepy {
                self.unheard.insert(resource);
            } else {
                self.due.push_front((resource, None));
            }
        }
    }

    /// Devices that are no longer registered.
    fn forget(&mut self, ids: &BTreeSet<Uuid>) {
        self.due.retain(|(id, _)| !ids.contains(id));
        self.unheard.retain(|id| !ids.contains(id));
        self.asked.retain(|id, _| !ids.contains(id));
    }
}

impl Actor {
    /// [`Action::ReadOtaVersion`]: the device's OTA client version is read unless zeesm knows it.
    /// Answers `{"read": "known" | "queued" | "when_heard" | "asked_before"}`.
    pub(super) fn read_ota_version(&mut self, principal: &str, resource: Uuid) -> ApiResult<Value> {
        let policy = self.policy(principal)?;
        policy.require("network.manage")?;
        let (network, battery) = self
            .inventory
            .resources
            .get(&resource)
            .filter(|r| policy.resource(r))
            .map(|r| (r.network_id, availability_tracking::passive(r)))
            .ok_or_else(|| ApiError::new(404, "not_found", "resource not found"))?;
        let descriptor = self.inventory.descriptors.get(&resource);
        if descriptor
            .and_then(ota_check::ota_client_endpoint)
            .is_none()
        {
            return Err(ApiError::new(
                422,
                "ota_unsupported",
                "The device has no OTA Upgrade client.",
            ));
        }
        if self.ota_identities.borrow().contains_key(&resource) {
            return Ok(json!({"read":"known"}));
        }
        let sleepy = crate::device_signal::sleepy(
            descriptor.and_then(|d| d.node.as_ref().map(|n| n.logical_type)),
            battery,
        );
        let resources = &self.inventory.resources;
        let asked =
            self.ota_version_reads
                .ask(resource, sleepy, self.config.device_limit(), |id| {
                    resources.contains_key(id)
                });
        match asked {
            Asked::Before => Ok(json!({"read":"asked_before"})),
            Asked::Full => Err(ApiError::new(
                429,
                "resource_limit",
                "As many version reads are asked for as devices may be registered.",
            )),
            Asked::WhenHeard => Ok(json!({"read":"when_heard"})),
            Asked::Queued => {
                self.next_ota_version_read(network);
                Ok(json!({"read":"queued"}))
            }
        }
    }

    /// A frame from the device: a read that waited for it is sent while the device is awake.
    pub(super) fn ota_version_heard(&mut self, id: Uuid) {
        if !self.ota_version_reads.unheard.contains(&id) {
            return;
        }
        // Learned meanwhile, from the device's own query or a firmware check.
        if self.ota_identities.borrow().contains_key(&id) {
            self.ota_version_reads.unheard.remove(&id);
            return;
        }
        let Some(network) = self.inventory.resources.get(&id).map(|r| r.network_id) else {
            return;
        };
        if self
            .ota_version_reads
            .heard(id, tokio::time::Instant::now())
        {
            self.next_ota_version_read(network);
        }
    }

    /// Sends the next due read of `network` once it runs and has none in flight: of a device
    /// that is on it, has not left and whose version zeesm still does not know.
    pub(super) fn next_ota_version_read(&mut self, network: Uuid) {
        let ready = self.radios.contains_key(&network)
            && self
                .inventory
                .networks
                .get(&network)
                .is_some_and(|n| n.state == "ready");
        if !ready || self.ota_version_reads.flying_on(network) {
            return;
        }
        let resources = &self.inventory.resources;
        self.ota_version_reads
            .due
            .retain(|(id, _)| resources.contains_key(id));
        let now = tokio::time::Instant::now();
        loop {
            let resources = &self.inventory.resources;
            let Some(resource) = self.ota_version_reads.take(now, |id| {
                resources
                    .get(&id)
                    .is_some_and(|r| r.network_id == network && r.left_at.is_none())
            }) else {
                return;
            };
            // Learned meanwhile, from the device's own query or a firmware check.
            if self.ota_identities.borrow().contains_key(&resource) {
                continue;
            }
            let endpoint = self
                .inventory
                .descriptors
                .get(&resource)
                .and_then(ota_check::ota_client_endpoint);
            let ieee = self
                .inventory
                .resources
                .get(&resource)
                .and_then(|r| r.external_ids.ieee())
                .map(String::from);
            let (Some(endpoint), Some(ieee)) = (endpoint, ieee) else {
                continue;
            };
            let command = ota_check::identity_read(resource, ieee, endpoint, now + ota_check::READ);
            let id = command.id;
            let sent = self
                .radios
                .get(&network)
                .is_some_and(|worker| worker.commands.try_send(command).is_ok());
            if sent {
                self.ota_version_reads.sent(id, network, resource);
            } else {
                // The radio queue is full: the read waits for the next checkpoint tick.
                self.ota_version_reads.due.push_front((resource, None));
            }
            return;
        }
    }

    /// Whether a radio command is a caller's version read (no operation record owns it).
    pub(super) fn ota_version_read(&self, command: Uuid) -> bool {
        self.ota_version_reads.flying.contains_key(&command)
    }

    /// A version read ended: answered (`result`), or not.
    pub(super) fn ota_version_answered(&mut self, command: Uuid, result: Option<&Value>) {
        let Some((network, resource)) = self.ota_version_reads.landed(command) else {
            return;
        };
        match result.map(ota_check::read_identity) {
            Some(Ok(identity)) if self.inventory.resources.contains_key(&resource) => {
                self.remember_ota_identity(resource, identity);
            }
            Some(Ok(_)) => {}
            // It answered without its versions: reading it again tells nothing new.
            Some(Err(reason)) => {
                tracing::info!(%resource, reason, "the device's OTA client did not tell its version");
            }
            None => {
                tracing::info!(%resource, "the device did not answer the read of its OTA client version");
                self.ota_version_reads.unanswered(resource);
            }
        }
        self.next_ota_version_read(network);
    }

    /// Reads that wait for a full radio queue to drain start again.
    pub(super) fn ota_version_reads_tick(&mut self) {
        let resources = &self.inventory.resources;
        let networks: BTreeSet<Uuid> = self
            .ota_version_reads
            .due
            .iter()
            .filter_map(|(id, _)| resources.get(id).map(|r| r.network_id))
            .collect();
        for network in networks {
            self.next_ota_version_read(network);
        }
    }

    /// The network's radio stopped: its reads in flight wait again.
    pub(super) fn end_ota_version_reads(&mut self, network: Uuid) {
        self.ota_version_reads.stopped(network);
    }

    /// A saved network's devices left memory.
    pub(super) fn ota_version_reads_forget(&mut self, ids: &BTreeSet<Uuid>) {
        self.ota_version_reads.forget(ids);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::Instant;

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    #[test]
    fn a_device_is_asked_for_once_in_a_run_within_the_device_limit() {
        let mut reads = Reads::default();
        assert_eq!(reads.ask(id(1), false, 2, |_| true), Asked::Queued);
        assert_eq!(reads.ask(id(1), false, 2, |_| true), Asked::Before);
        assert_eq!(reads.ask(id(2), true, 2, |_| true), Asked::WhenHeard);
        // The limit holds while every device asked for is registered; one that is not makes room.
        assert_eq!(reads.ask(id(3), false, 2, |_| true), Asked::Full);
        assert_eq!(reads.ask(id(3), false, 2, |d| *d != id(1)), Asked::Queued);
        assert_eq!(
            reads.asked.keys().copied().collect::<Vec<_>>(),
            [id(2), id(3)]
        );
    }

    #[test]
    fn a_device_that_sleeps_is_read_when_heard_and_again_at_most_three_times() {
        let mut reads = Reads::default();
        let now = Instant::now();
        assert_eq!(reads.ask(id(1), true, 8, |_| true), Asked::WhenHeard);
        assert_eq!(reads.ask(id(2), false, 8, |_| true), Asked::Queued);
        // Before it is heard only the device that stays awake is due.
        assert_eq!(reads.take(now, |_| true), Some(id(2)));
        assert_eq!(reads.take(now, |_| true), None);
        for attempt in 1..=ATTEMPTS {
            assert!(reads.heard(id(1), now), "attempt {attempt}");
            // Heard again before its read went out: it is due once.
            assert!(!reads.heard(id(1), now));
            assert_eq!(reads.take(now, |_| true), Some(id(1)));
            reads.sent(id(100), id(9), id(1));
            assert_eq!(reads.landed(id(100)), Some((id(9), id(1))));
            reads.unanswered(id(1));
        }
        // Three reads went unanswered: its next frame starts none.
        assert!(!reads.heard(id(1), now));
        assert!(reads.due.is_empty());
    }

    #[test]
    fn a_device_heard_too_long_before_its_turn_waits_for_its_next_frame_uncounted() {
        let mut reads = Reads::default();
        let heard = Instant::now();
        assert_eq!(reads.ask(id(1), true, 8, |_| true), Asked::WhenHeard);
        assert_eq!(reads.ask(id(2), false, 8, |_| true), Asked::Queued);
        assert!(reads.heard(id(1), heard));
        // A heard device goes first.
        assert_eq!(
            reads.due.iter().map(|(d, _)| *d).collect::<Vec<_>>(),
            [id(1), id(2)]
        );
        let late = heard + AWAKE + std::time::Duration::from_millis(1);
        assert_eq!(reads.take(late, |_| true), Some(id(2)));
        assert!(reads.unheard.contains(&id(1)));
        assert_eq!(reads.asked[&id(1)].sent, 0);
        assert!(reads.heard(id(1), late));
        assert_eq!(reads.take(late, |_| true), Some(id(1)));
    }

    #[test]
    fn the_first_ready_device_is_read_and_the_others_keep_their_order() {
        let mut reads = Reads::default();
        for n in 1..=3 {
            assert_eq!(reads.ask(id(n), false, 8, |_| true), Asked::Queued);
        }
        let now = Instant::now();
        assert_eq!(reads.take(now, |d| d != id(1)), Some(id(2)));
        assert_eq!(reads.take(now, |_| false), None);
        assert_eq!(
            reads.due.iter().map(|(d, _)| *d).collect::<Vec<_>>(),
            [id(1), id(3)]
        );
    }

    #[test]
    fn reads_of_a_stopped_radio_wait_again_uncounted_and_forgotten_devices_go() {
        let (network, other) = (id(10), id(11));
        let mut reads = Reads::default();
        for n in 1..=3 {
            assert_eq!(reads.ask(id(n), false, 8, |_| true), Asked::Queued);
        }
        assert_eq!(reads.ask(id(4), true, 8, |_| true), Asked::WhenHeard);
        let now = Instant::now();
        assert_eq!(reads.take(now, |d| d == id(2)), Some(id(2)));
        reads.sent(id(100), network, id(2));
        assert!(reads.heard(id(4), now));
        assert_eq!(reads.take(now, |d| d == id(4)), Some(id(4)));
        reads.sent(id(101), network, id(4));
        reads.sent(id(102), other, id(5));
        assert!(reads.flying_on(network));
        reads.stopped(network);
        assert!(!reads.flying_on(network));
        assert!(reads.flying_on(other));
        // The awake device is due again first; the sleeping one waits for its next frame.
        assert_eq!(
            reads.due.iter().map(|(d, _)| *d).collect::<Vec<_>>(),
            [id(2), id(1), id(3)]
        );
        assert!(reads.unheard.contains(&id(4)));
        assert_eq!((reads.asked[&id(2)].sent, reads.asked[&id(4)].sent), (0, 0));
        reads.forget(&BTreeSet::from([id(1), id(2), id(4)]));
        assert_eq!(
            reads.due.iter().map(|(d, _)| *d).collect::<Vec<_>>(),
            [id(3)]
        );
        assert!(reads.unheard.is_empty());
        assert_eq!(reads.asked.keys().copied().collect::<Vec<_>>(), [id(3)]);
    }
}
