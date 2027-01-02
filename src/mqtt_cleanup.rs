//! Incremental retained-topic removal. The durable ledger remains authoritative. Each topic in
//! flight has its own exact subscription, so its tombstone echo arrives whatever its prefix or
//! form, and the broker sends no other retained discovery to the connector.
use super::*;
use std::ops::Bound::{Excluded, Included, Unbounded};
use tokio::time::Instant;

const IN_FLIGHT: usize = crate::mqtt_discovery::CONFIRM_LIMIT;
const RETRY: Duration = Duration::from_secs(5);
/// How long an echoed removal waits for the other in-flight topics' echoes before it is
/// confirmed on its own; confirmations of the topics echoed meanwhile share one commit.
const COALESCE: Duration = Duration::from_millis(100);

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Availability,
    Discovery,
}
#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    Echo,
    Persist,
    Unsubscribe,
}
struct Flight {
    kind: Kind,
    generation: Uuid,
    phase: Phase,
    due: Instant,
}
#[derive(Default)]
pub(super) struct Scheduler {
    flights: BTreeMap<String, Flight>,
    availability_after: Option<String>,
    discovery_after: Option<String>,
    discovery_next: bool,
}

pub(super) fn replan(cache: &mut Cache) {
    // At most eight entries; preserve already observed echoes across a new
    // ledger generation, but cancel removal if the topic becomes desired again.
    cache.cleanup.flights.retain(|topic, flight| {
        let pending = match flight.kind {
            Kind::Availability => &cache.availability_removals,
            Kind::Discovery => &cache.discovery_removals,
        };
        if let Some(generation) = pending.get(topic) {
            flight.generation = *generation;
        } else {
            flight.phase = Phase::Unsubscribe;
            flight.due = Instant::now();
        }
        true
    });
}

fn candidate(cache: &Cache, kind: Kind) -> Option<(&String, &Uuid)> {
    let (pending, after) = match kind {
        Kind::Availability => (
            &cache.availability_removals,
            &cache.cleanup.availability_after,
        ),
        Kind::Discovery => (&cache.discovery_removals, &cache.cleanup.discovery_after),
    };
    let start = after.as_ref().map_or(Unbounded, Excluded);
    let end = after.as_ref().map_or(Unbounded, Included);
    // Ordered seek and wrap visit no more than eight occupied slots before
    // finding work; no repeated whole-ledger scan or second queue of topics.
    pending
        .range::<String, _>((start, Unbounded))
        .chain(pending.range::<String, _>((Unbounded, end)))
        .find(|(topic, _)| !cache.cleanup.flights.contains_key(*topic))
}

/// The scheduler's next action at `now`.
#[derive(Debug, PartialEq)]
enum Next {
    /// Confirm every echoed removal in one ledger commit.
    Persist(Vec<String>),
    /// A missed echo or a retried unsubscribe.
    Due(String),
    /// Publish the tombstone of a topic not yet in flight.
    Start(Kind, String, Uuid),
    Idle,
}

fn next(cache: &Cache, now: Instant) -> Next {
    let flights = &cache.cleanup.flights;
    // Planning failed: old cached ownership must not drive deletion until it is retried; the
    // current model may have made a topic desired again.
    if cache.availability_topics.is_none()
        || cache.discovery_topics.is_none()
        || cache.retry_after.is_some()
    {
        return Next::Idle;
    }
    let filling = flights.len() < IN_FLIGHT
        && (candidate(cache, Kind::Availability).is_some()
            || candidate(cache, Kind::Discovery).is_some());
    let persist = flights
        .iter()
        .filter(|(_, f)| f.phase == Phase::Persist)
        .collect::<Vec<_>>();
    // Echoed removals are confirmed together once the in-flight slots are full and none still
    // awaits its echo, or when the first of them has waited long enough. A failed batch keeps
    // its retry delay, so it is retried as a whole, not at once.
    let echoing = flights.values().any(|f| f.phase == Phase::Echo);
    if !persist.is_empty()
        && (persist.iter().any(|(_, f)| f.due <= now)
            || !filling && !echoing && persist.iter().all(|(_, f)| f.due <= now + COALESCE))
    {
        return Next::Persist(persist.into_iter().map(|(t, _)| t.clone()).collect());
    }
    if let Some((topic, _)) = flights
        .iter()
        .filter(|(_, f)| f.phase != Phase::Persist && f.due <= now)
        .min_by_key(|(_, f)| f.due)
    {
        return Next::Due(topic.clone());
    }
    if filling {
        let kinds = if cache.cleanup.discovery_next {
            [Kind::Discovery, Kind::Availability]
        } else {
            [Kind::Availability, Kind::Discovery]
        };
        if let Some((kind, topic, generation)) = kinds.into_iter().find_map(|kind| {
            candidate(cache, kind).map(|(topic, generation)| (kind, topic.clone(), *generation))
        }) {
            return Next::Start(kind, topic, generation);
        }
    }
    Next::Idle
}

pub(super) fn deadline(cache: &Cache) -> Option<Instant> {
    let now = Instant::now();
    if next(cache, now) != Next::Idle {
        return Some(now);
    }
    if cache.availability_topics.is_none()
        || cache.discovery_topics.is_none()
        || cache.retry_after.is_some()
    {
        return None;
    }
    cache.cleanup.flights.values().map(|f| f.due).min()
}

/// No removal is awaiting its echo, persistence or unsubscribe.
pub(super) fn idle(cache: &Cache) -> bool {
    cache.cleanup.flights.is_empty()
}

pub(super) async fn wait(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

pub(super) fn echo(cache: &mut Cache, topic: &str) -> bool {
    if let Some(flight) = cache.cleanup.flights.get_mut(topic) {
        if flight.phase == Phase::Echo {
            flight.phase = Phase::Persist;
            flight.due = Instant::now() + COALESCE;
        }
        true
    } else {
        false
    }
}

/// The removals of `topics` as one ledger confirmation.
fn confirmation(cache: &Cache, topics: &[String]) -> crate::mqtt_discovery::Request {
    let (mut discovery, mut availability) = (vec![], vec![]);
    for topic in topics {
        let flight = &cache.cleanup.flights[topic];
        match flight.kind {
            Kind::Discovery => discovery.push((topic.clone(), flight.generation)),
            Kind::Availability => availability.push((topic.clone(), flight.generation)),
        }
    }
    crate::mqtt_discovery::Request::ConfirmRemovals {
        network: cache.network,
        discovery,
        availability,
    }
}

/// The confirmation committed; each topic still drops its exact subscription. Returns the topics
/// to unsubscribe now.
fn confirmed(cache: &mut Cache, topics: &[String]) -> Vec<String> {
    let mut unsubscribe = vec![];
    for topic in topics {
        let flight = cache.cleanup.flights.get_mut(topic).unwrap();
        flight.phase = Phase::Unsubscribe;
        flight.due = Instant::now();
        match flight.kind {
            Kind::Discovery => cache.discovery_removals.remove(topic),
            Kind::Availability => cache.availability_removals.remove(topic),
        };
        unsubscribe.push(topic.clone());
    }
    unsubscribe
}

/// A failed confirmation retries the whole batch later without publishing tombstones again.
fn failed(cache: &mut Cache, topics: &[String]) {
    for topic in topics {
        if let Some(flight) = cache.cleanup.flights.get_mut(topic) {
            flight.due = Instant::now() + RETRY;
        }
    }
}

/// Record a tombstone just published, or about to be, as in flight.
fn started(cache: &mut Cache, kind: Kind, topic: String, generation: Uuid) {
    cache.cleanup.discovery_next = kind == Kind::Availability;
    match kind {
        Kind::Availability => cache.cleanup.availability_after = Some(topic.clone()),
        Kind::Discovery => cache.cleanup.discovery_after = Some(topic.clone()),
    }
    cache.cleanup.flights.insert(
        topic,
        Flight {
            kind,
            generation,
            phase: Phase::Echo,
            due: Instant::now() + RETRY,
        },
    );
}

pub(super) async fn step(app: &App, client: &AsyncClient, cache: &mut Cache) {
    match next(cache, Instant::now()) {
        Next::Idle => {}
        Next::Persist(topics) => {
            let request = confirmation(cache, &topics);
            if app
                .call("mqtt", Action::DiscoveryLedger(request))
                .await
                .is_err()
            {
                failed(cache, &topics);
                return;
            }
            for topic in confirmed(cache, &topics) {
                unsubscribe(client, cache, topic).await;
            }
        }
        // A missed echo releases the slot, rotates behind other topics, and keeps durable
        // ownership. Exact subscriptions are bounded by the same eight slots, even when
        // unsubscribe needs to be retried.
        Next::Due(topic) => {
            if let Some(flight) = cache.cleanup.flights.get_mut(&topic) {
                flight.phase = Phase::Unsubscribe;
            }
            unsubscribe(client, cache, topic).await;
        }
        Next::Start(kind, topic, generation) => {
            let subscribed = client.subscribe(&topic, QoS::AtLeastOnce).await.is_ok();
            if subscribed {
                let _ = client
                    .publish(&topic, QoS::AtLeastOnce, true, Vec::<u8>::new())
                    .await;
            }
            started(cache, kind, topic, generation);
        }
    }
}

/// Drop a removed topic's exact subscription; a failure retries it later.
async fn unsubscribe(client: &AsyncClient, cache: &mut Cache, topic: String) {
    if client.unsubscribe(&topic).await.is_ok() {
        cache.cleanup.flights.remove(&topic);
    } else if let Some(flight) = cache.cleanup.flights.get_mut(&topic) {
        flight.due = Instant::now() + RETRY;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cache(discovery: usize, availability: usize) -> Cache {
        let mut cache = Cache::new(Uuid::new_v4());
        cache.discovery_topics = Some(vec![]);
        cache.availability_topics = Some(vec![]);
        let generation = Uuid::new_v4();
        for i in 0..discovery {
            cache.discovery_removals.insert(
                format!("homeassistant/sensor/zeesm_{i:04}/config"),
                generation,
            );
        }
        for i in 0..availability {
            cache
                .availability_removals
                .insert(format!("zeesm/n/0x{i:016x}/availability"), generation);
        }
        cache
    }
    /// Drive the scheduler with every tombstone echoed at once; `ledger` decides whether a
    /// confirmation commits. Returns the confirmations sent.
    fn drain(cache: &mut Cache, mut ledger: impl FnMut(&[String]) -> bool) -> Vec<Vec<String>> {
        let mut commits = vec![];
        for _ in 0..100_000 {
            match next(cache, Instant::now()) {
                Next::Idle => break,
                Next::Start(kind, topic, generation) => {
                    started(cache, kind, topic.clone(), generation);
                    echo(cache, &topic);
                }
                Next::Persist(topics) => {
                    let request = confirmation(cache, &topics);
                    let crate::mqtt_discovery::Request::ConfirmRemovals {
                        discovery,
                        availability,
                        ..
                    } = request
                    else {
                        unreachable!()
                    };
                    assert_eq!(discovery.len() + availability.len(), topics.len());
                    commits.push(topics.clone());
                    if ledger(&topics) {
                        // The availability subscriptions drop at once here.
                        for topic in confirmed(cache, &topics) {
                            cache.cleanup.flights.remove(&topic);
                        }
                    } else {
                        failed(cache, &topics);
                    }
                }
                Next::Due(topic) => {
                    cache.cleanup.flights.remove(&topic);
                }
            }
        }
        commits
    }

    #[test]
    fn retired_topics_are_confirmed_eight_per_commit() {
        let mut cache = cache(1000, 0);
        let commits = drain(&mut cache, |_| true);
        assert_eq!(commits.len(), 125);
        assert!(commits.iter().all(|c| c.len() == IN_FLIGHT));
        assert!(cache.discovery_removals.is_empty() && idle(&cache));
        // Discovery and availability topics share the commits.
        let mut cache = self::cache(996, 4);
        let commits = drain(&mut cache, |_| true);
        assert_eq!(commits.len(), 125);
        assert!(cache.availability_removals.is_empty() && idle(&cache));
    }

    #[test]
    fn a_failed_commit_retries_its_whole_batch_later_without_new_tombstones() {
        let mut cache = cache(20, 0);
        let mut attempts = 0;
        let commits = drain(&mut cache, |_| {
            attempts += 1;
            attempts > 1
        });
        // The first batch failed; nothing else ran until it was retried. Its topics stay in
        // flight, waiting for the retry, without being published again.
        assert_eq!(commits.len(), 1);
        let first = commits[0].clone();
        assert_eq!(first.len(), IN_FLIGHT);
        assert_eq!(next(&cache, Instant::now()), Next::Idle);
        assert!(
            first
                .iter()
                .all(|t| cache.cleanup.flights[t].phase == Phase::Persist)
        );
        let later = Instant::now() + RETRY + Duration::from_millis(1);
        assert_eq!(next(&cache, later), Next::Persist(first));
    }

    #[test]
    fn a_topic_desired_again_is_never_confirmed() {
        let mut cache = cache(3, 0);
        for _ in 0..3 {
            let Next::Start(kind, topic, generation) = next(&cache, Instant::now()) else {
                panic!("expected a tombstone");
            };
            started(&mut cache, kind, topic.clone(), generation);
            echo(&mut cache, &topic);
        }
        // A new plan wants the first topic again before its removal is confirmed.
        let wanted = cache.discovery_removals.keys().next().unwrap().clone();
        cache.discovery_removals.remove(&wanted);
        replan(&mut cache);
        let Next::Persist(topics) = next(&cache, Instant::now()) else {
            panic!("expected a confirmation");
        };
        assert_eq!(topics.len(), 2);
        assert!(!topics.contains(&wanted));
    }

    #[test]
    fn a_new_plan_carries_its_generation_into_the_confirmation() {
        let mut cache = cache(1, 0);
        let Next::Start(kind, topic, generation) = next(&cache, Instant::now()) else {
            panic!("expected a tombstone");
        };
        started(&mut cache, kind, topic.clone(), generation);
        echo(&mut cache, &topic);
        let replanned = Uuid::new_v4();
        cache.discovery_removals.insert(topic.clone(), replanned);
        replan(&mut cache);
        let crate::mqtt_discovery::Request::ConfirmRemovals { discovery, .. } =
            confirmation(&cache, std::slice::from_ref(&topic))
        else {
            unreachable!()
        };
        assert_eq!(discovery, vec![(topic, replanned)]);
    }
}
