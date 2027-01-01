//! Bounded transport admission. A quiet client consumes no timer task.
use std::{
    collections::{BTreeMap, VecDeque},
    net::IpAddr,
    time::{Duration, Instant},
};
pub struct Bucket {
    tokens: f64,
    at: Instant,
}
impl Bucket {
    fn new() -> Self {
        Self {
            tokens: 40.0,
            at: Instant::now(),
        }
    }
    fn take(&mut self) -> bool {
        let now = Instant::now();
        self.tokens = (self.tokens + now.duration_since(self.at).as_secs_f64() * 20.0).min(40.0);
        self.at = now;
        if self.tokens < 1.0 {
            false
        } else {
            self.tokens -= 1.0;
            true
        }
    }
}
#[derive(Default)]
pub struct Limits {
    principals: BTreeMap<String, Bucket>,
    failures: BTreeMap<IpAddr, VecDeque<Instant>>,
    global_failures: VecDeque<Instant>,
    session_probes: Option<Bucket>,
}
impl Limits {
    pub fn request(&mut self, principal: &str) -> bool {
        if !self.principals.contains_key(principal) && self.principals.len() >= 65 {
            // A completely refilled bucket has the same allowance as a new one.
            // Reclaim only those entries, on demand, so live grant replacement
            // cannot permanently fill the bounded map with obsolete identities.
            let now = Instant::now();
            self.principals
                .retain(|_, bucket| now.duration_since(bucket.at) < Duration::from_secs(2));
            if self.principals.len() >= 65 {
                return false;
            }
        }
        self.principals
            .entry(principal.into())
            .or_insert_with(Bucket::new)
            .take()
    }
    pub fn session_probe(&mut self) -> bool {
        self.session_probes.get_or_insert_with(Bucket::new).take()
    }
    /// Check the failure budget without recording an attempt.
    pub fn failures_exhausted(&mut self, source: IpAddr) -> bool {
        let now = Instant::now();
        let window = Duration::from_secs(60);
        self.global_failures
            .retain(|t| now.duration_since(*t) < window);
        self.global_failures.len() >= 20
            || self.failures.get(&source).is_some_and(|v| {
                v.iter()
                    .filter(|t| now.duration_since(**t) < window)
                    .count()
                    >= 5
            })
    }
    /// Return false once the source or global authentication-failure budget is exhausted.
    pub fn failure(&mut self, source: IpAddr) -> bool {
        let now = Instant::now();
        let window = Duration::from_secs(60);
        self.global_failures
            .retain(|t| now.duration_since(*t) < window);
        self.failures.retain(|_, v| {
            v.retain(|t| now.duration_since(*t) < window);
            !v.is_empty()
        });
        if self.global_failures.len() >= 20
            || self.failures.get(&source).is_some_and(|v| v.len() >= 5)
            || (!self.failures.contains_key(&source) && self.failures.len() >= 1024)
        {
            return false;
        }
        self.global_failures.push_back(now);
        self.failures.entry(source).or_default().push_back(now);
        true
    }
}
