//! Device availability: last-seen tracking, timeout transitions and bounded pings.
//! Last-seen times, last-hop reception and offline counts are runtime state; a restart
//! begins a fresh window for every device and forgets when each was last heard and how
//! often it went offline.
use super::*;
use std::{collections::HashMap, time::Instant as Clock};

#[derive(Default)]
pub(super) struct Tracker {
    /// One fixed-size entry per device, bounded by the inventory.
    seen: HashMap<Uuid, Seen>,
    pinged: HashMap<Uuid, Clock>,
    /// One ping in flight per network: operation-free radio work keyed by command ID.
    in_flight: HashMap<Uuid, (Uuid, Uuid)>,
    /// After a ping ends, the next evaluation runs before the 30-second tick, so the
    /// network's next due device is pinged without waiting for it.
    retry_at: Option<Clock>,
}
/// Delay before the network's next due device is pinged after a failed ping.
const RETRY: std::time::Duration = std::time::Duration::from_secs(3);
/// How long after a trust-center rejoin report the device's announcement belongs to it.
const REJOIN_ANNOUNCEMENT: std::time::Duration = std::time::Duration::from_secs(30);
/// Delay before a device whose ping failed is pinged again.
const FAILED_PING_RETRY: std::time::Duration = std::time::Duration::from_secs(30);
/// How many times faster availability time runs: 1, except that debug builds let a test set
/// `ZEESM_TEST_AVAILABILITY_SCALE=N` to count each second since a device was heard or pinged as
/// N seconds and to evaluate N times as often. Configured timeouts and everything the API
/// reports stay as they are.
fn time_scale() -> u32 {
    #[cfg(debug_assertions)]
    if let Some(scale) = std::env::var("ZEESM_TEST_AVAILABILITY_SCALE")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .filter(|scale| *scale >= 1)
    {
        return scale;
    }
    1
}
/// The ping time to record for a device whose ping just failed, so that the once-per-quarter
/// rule makes it due again after [`FAILED_PING_RETRY`], or after a whole quarter if that is
/// shorter.
fn retry_after_failure(now: Clock, quarter: std::time::Duration) -> Clock {
    let wait = FAILED_PING_RETRY.min(quarter);
    now.checked_sub(quarter - wait).unwrap_or(now)
}
/// Battery-powered (never pinged) whenever any component reports a battery level, as the
/// battery planner counts it; vendor data carries some of them.
pub(super) fn passive(r: &Resource) -> bool {
    r.components
        .iter()
        .any(|c| c.capabilities.iter().any(|v| crate::battery::powering(v)))
}
#[derive(Clone, Copy, Default)]
struct Seen {
    /// Start of the current silence window; a network (re)attachment clears it so the next
    /// evaluation starts a fresh one.
    window: Option<Clock>,
    /// The device's most recent received frame since the process started.
    heard: Option<Heard>,
    /// Online-to-offline timeouts since the process started, read by the network checkup.
    offline: u16,
    /// The device's most recent rejoin or announcement since the process started.
    rejoin: Option<(Clock, radio::Rejoin)>,
}
/// When a device was last heard, with the last-hop reception of the most recent frame that
/// carried one. Runtime state only: never persisted, published or streamed.
#[derive(Clone, Copy, Debug)]
pub(super) struct Heard {
    pub at: Clock,
    pub link: radio::Link,
}

impl Actor {
    /// Any frame from a device proves it reachable. `heard` is the frame's reception, or
    /// `None` for values a coordinator held rather than a frame received now.
    pub(super) fn mark_seen(&mut self, id: Uuid, heard: Option<radio::Link>) {
        self.seen(id, heard);
        // A firmware update waiting for the device offers its image while the device listens,
        // and a read of its OTA client version waiting for it goes out.
        if heard.is_some() {
            self.ota_heard(id);
            self.ota_version_heard(id);
        }
    }
    /// The device's OTA request proves it reachable; the request itself goes to the update.
    pub(super) fn mark_seen_asking(&mut self, id: Uuid, link: radio::Link) {
        self.seen(id, Some(link));
    }
    fn seen(&mut self, id: Uuid, heard: Option<radio::Link>) {
        // A reconciliation waiting for the device may run now that it answers.
        self.reconcile_heard(id);
        let now = Clock::now();
        let seen = self.availability_tracker.seen.entry(id).or_default();
        seen.window = Some(now);
        if let Some(link) = heard {
            // A frame without reception data keeps the last reported values.
            let link = match seen.heard {
                Some(previous) if !link.known() => previous.link,
                _ => link,
            };
            seen.heard = Some(Heard { at: now, link });
        }
        // A device that left returns through its join interview, not a stray frame.
        let ready = self.inventory.resources.get(&id).is_some_and(|r| {
            r.availability != "online"
                && r.left_at.is_none()
                && self.radios.contains_key(&r.network_id)
        });
        if ready {
            self.set_device_availability(id, "online");
        }
    }

    fn set_device_availability(&mut self, id: Uuid, availability: &str) {
        let Some(resource) = self.inventory.resources.get_mut(&id) else {
            return;
        };
        resource.availability = availability.into();
        resource.revision = (resource.revision.parse::<u64>().unwrap_or(0) + 1).to_string();
        let value = json!(resource);
        self.emit(
            "resource.upsert",
            Target {
                kind: "resource".into(),
                id: id.to_string(),
            },
            value,
        );
    }

    /// A network is ready again. A battery device or a Green Power device cannot be asked
    /// and transmits on its own schedule, so each one that has not left is online (a battery
    /// device with a fresh window) instead of unavailable until it next transmits. A mains
    /// device stays unavailable, and refuses control, until a recovery interview or a frame
    /// proves it reachable again.
    pub(super) fn availability_network_ready(&mut self, network: Uuid) {
        let back: Vec<Uuid> = self
            .inventory
            .resources
            .values()
            .filter(|r| {
                r.network_id == network
                    && r.left_at.is_none()
                    && r.availability != "online"
                    && (passive(r) || r.profile_id == crate::profiles::GREEN_POWER_PROFILE)
            })
            .map(|r| r.id)
            .collect();
        for id in back {
            self.set_device_availability(id, "online");
        }
    }

    /// A network (re)attached or detached: restart every device window on it. When each
    /// device was last heard stays known until the process ends.
    pub(super) fn availability_reset(&mut self, network: Uuid) {
        let resources = &self.inventory.resources;
        let on = |id: &Uuid| resources.get(id).is_some_and(|r| r.network_id == network);
        for (id, seen) in &mut self.availability_tracker.seen {
            if on(id) {
                seen.window = None;
            }
        }
        self.availability_tracker.pinged.retain(|id, _| !on(id));
    }

    /// A network was saved to disk: its devices' windows and last-heard times go with it.
    pub(super) fn availability_forget(&mut self, ids: &std::collections::BTreeSet<Uuid>) {
        self.availability_tracker
            .seen
            .retain(|id, _| !ids.contains(id));
        self.availability_tracker
            .pinged
            .retain(|id, _| !ids.contains(id));
    }

    /// The last frame received from a device since the process started, if any.
    pub(super) fn heard(&self, id: Uuid) -> Option<Heard> {
        self.availability_tracker.seen.get(&id)?.heard
    }

    /// A known device rejoined or announced itself: it is on the air, so it is online unless
    /// it left (a device that left returns through its join interview). The announcement a
    /// device sends right after the trust center reported its rejoin belongs to that rejoin,
    /// whose kind the record keeps.
    pub(super) fn availability_rejoined(&mut self, id: Uuid, kind: radio::Rejoin) {
        self.mark_seen(id, None);
        // A rejoin or announcement is a frame the device just sent.
        self.ota_heard(id);
        self.ota_version_heard(id);
        if let Some(seen) = self.availability_tracker.seen.get_mut(&id) {
            let follows_rejoin = kind == radio::Rejoin::Announce
                && seen.rejoin.is_some_and(|(at, previous)| {
                    matches!(
                        previous,
                        radio::Rejoin::SecuredRejoin | radio::Rejoin::TrustCenterRejoin
                    ) && at.elapsed() < REJOIN_ANNOUNCEMENT
                });
            if !follows_rejoin {
                seen.rejoin = Some((Clock::now(), kind));
            }
        }
    }

    /// The device's most recent rejoin since the process started: how long ago and its kind.
    pub(super) fn last_rejoin(&self, id: Uuid) -> Option<(std::time::Duration, radio::Rejoin)> {
        let (at, kind) = self.availability_tracker.seen.get(&id)?.rejoin?;
        Some((at.elapsed(), kind))
    }

    /// The availability rule a device follows: the gateway settings and its own.
    pub(super) fn availability_policy(&self, r: &Resource) -> crate::availability::Policy {
        self.config
            .availability
            .policy(passive(r), r.availability_settings.as_ref())
    }

    /// How often a device timed out from online to offline since the process started.
    pub(super) fn offline_count(&self, id: Uuid) -> u16 {
        let seen = self.availability_tracker.seen.get(&id);
        seen.map_or(0, |seen| seen.offline)
    }

    pub(super) fn availability_ping(&self, id: Uuid) -> bool {
        self.availability_tracker.in_flight.contains_key(&id)
    }

    /// A ping finished; any device reply already passed through `mark_seen`.
    pub(super) fn availability_ping_done(&mut self, id: Uuid) {
        self.availability_tracker.in_flight.remove(&id);
        // Pings are serialized per network: evaluate again now so the next due device is
        // pinged without waiting a whole tick (otherwise later devices starve and time out).
        self.availability_tracker.retry_at = Some(Clock::now());
    }
    /// A ping failed or expired. One lost exchange must not mark a responsive device
    /// offline, so the device is asked again, but only after [`FAILED_PING_RETRY`] (or its
    /// quarter window, if shorter): a device that cannot answer, asleep or gone, is not
    /// pinged every few seconds. The network's next due device goes shortly.
    pub(super) fn availability_ping_failed(&mut self, id: Uuid) {
        if let Some((_, resource)) = self.availability_tracker.in_flight.remove(&id) {
            let quarter = self.inventory.resources.get(&resource).map_or(
                std::time::Duration::from_secs(self.config.availability.active_timeout_seconds),
                |r| self.availability_policy(r).timeout,
            ) / 4;
            let pinged = retry_after_failure(Clock::now(), quarter);
            self.availability_tracker.pinged.insert(resource, pinged);
            self.availability_tracker.retry_at = Some(Clock::now() + RETRY);
        }
    }
    pub(super) fn availability_deadline(&self) -> Option<tokio::time::Instant> {
        self.availability_tracker
            .retry_at
            .map(tokio::time::Instant::from_std)
    }

    /// Periodic evaluation from the actor's 30-second maintenance tick.
    pub(super) fn availability_tick(&mut self) {
        self.availability_tracker.retry_at = None;
        let now = Clock::now();
        let scale = time_scale();
        let mut changes = vec![];
        let mut pings = vec![];
        for r in self.inventory.resources.values() {
            if r.availability != "online" || !self.radios.contains_key(&r.network_id) {
                continue;
            }
            // A Green Power device transmits only when used and cannot be asked anything, so
            // silence says nothing about it.
            if r.profile_id == crate::profiles::GREEN_POWER_PROFILE {
                continue;
            }
            // Devices first seen online start their window now (startup or reconnect grace).
            let seen = *self
                .availability_tracker
                .seen
                .entry(r.id)
                .or_default()
                .window
                .get_or_insert(now);
            let policy = self.availability_policy(r);
            let since_ping = self
                .availability_tracker
                .pinged
                .get(&r.id)
                .map(|t| now - *t);
            match crate::availability::decide(
                &policy,
                (now - seen) * scale,
                since_ping.map(|d| d * scale),
            ) {
                crate::availability::Decision::Unavailable => changes.push(r.id),
                crate::availability::Decision::Ping => pings.push((r.network_id, r.id)),
                crate::availability::Decision::Keep => {}
            }
        }
        for id in changes {
            self.availability_tracker.pinged.remove(&id);
            if let Some(seen) = self.availability_tracker.seen.get_mut(&id) {
                seen.offline = seen.offline.saturating_add(1);
            }
            // Distinct from network-level "unavailable": the device timed out but stays
            // controllable, since a reply is how it returns.
            self.set_device_availability(id, "offline");
        }
        for (network, id) in pings {
            if self
                .availability_tracker
                .in_flight
                .values()
                .any(|(n, _)| *n == network)
            {
                continue;
            }
            if self.send_availability_ping(network, id) {
                self.availability_tracker.pinged.insert(id, now);
            }
        }
        // Forget devices that no longer exist; bounded by the inventory.
        let resources = &self.inventory.resources;
        self.availability_tracker
            .seen
            .retain(|id, _| resources.contains_key(id));
        self.availability_tracker
            .pinged
            .retain(|id, _| resources.contains_key(id));
        // Faster availability time also evaluates more often than the 30-second tick.
        if scale > 1 {
            let next = now + std::time::Duration::from_secs(30) / scale;
            let retry = &mut self.availability_tracker.retry_at;
            *retry = Some(retry.map_or(next, |at| at.min(next)));
        }
    }

    /// Read the first readable component: an ordinary bounded radio request whose reply
    /// marks the device seen. It creates no operation record.
    fn send_availability_ping(&mut self, network: Uuid, id: Uuid) -> bool {
        let Some(resource) = self.inventory.resources.get(&id) else {
            return false;
        };
        let Some(ieee) = resource.external_ids.ieee().map(String::from) else {
            return false;
        };
        let Some(component) = resource.components.iter().find(|c| {
            c.capabilities
                .iter()
                .any(|cap| cap["properties"].as_object().is_some_and(|p| !p.is_empty()))
        }) else {
            return false;
        };
        let Some(worker) = self.radios.get(&network) else {
            return false;
        };
        let command = Uuid::new_v4();
        let request = OperationRequest {
            request_id: command,
            admit_before: now(),
            target: Target {
                kind: "component".into(),
                id: component.id.to_string(),
            },
            action: "device.read".into(),
            arguments: json!({}),
            timeout_ms: 10_000,
            expected_revision: None,
            confirm_within_ms: None,
        };
        let sent = worker
            .commands
            .try_send(radio::Command {
                _reservation: None,
                id: command,
                request,
                ieee: Some(ieee),
                endpoint: Some(component.endpoint),
                address: None,
                deadline: tokio::time::Instant::now() + std::time::Duration::from_secs(10),
            })
            .is_ok();
        if sent {
            self.availability_tracker
                .in_flight
                .insert(command, (network, id));
        }
        sent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_ping_is_retried_after_thirty_seconds_not_at_once() {
        let now = Clock::now() + std::time::Duration::from_secs(3600);
        let quarter = std::time::Duration::from_secs(150);
        // Due again once a quarter has passed since the recorded time: 30 seconds from now.
        let pinged = retry_after_failure(now, quarter);
        assert_eq!(now - pinged, quarter - FAILED_PING_RETRY);
        let settings = crate::availability::Settings::default();
        let policy = settings.policy(false, None);
        let silent = std::time::Duration::from_secs(settings.active_timeout_seconds - 60);
        let since = |at: Clock| Some(at - pinged);
        assert!(matches!(
            crate::availability::decide(
                &policy,
                silent,
                since(now + std::time::Duration::from_secs(3))
            ),
            crate::availability::Decision::Keep
        ));
        assert!(matches!(
            crate::availability::decide(&policy, silent, since(now + FAILED_PING_RETRY)),
            crate::availability::Decision::Ping
        ));
        // A short window retries after its whole quarter.
        let short = std::time::Duration::from_secs(15);
        assert_eq!(retry_after_failure(now, short), now);
    }
}
