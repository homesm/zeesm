//! Only running operations retain decoded payloads; terminal bodies live in SQLite. Compact
//! metadata stays in memory while an operation runs and for [`RECENT`] after its last change,
//! which covers its admission window (at most 60 seconds) and the replay window of its changes;
//! a succeeded backup export keeps it while its artifact can be downloaded. Every other
//! retained operation keeps a 40-byte entry that finds its request and its row in SQLite, so
//! the index grows with recent activity rather than with the one-hour retention. Operations the
//! gateway submits for itself ([`Log::mark_automatic`]) skip the recent window: no client
//! retries their requests, and the automatic work that follows them reads their status from
//! the compact entry.
use crate::model::{Operation, Target};
use std::collections::{BTreeMap, BTreeSet};
use std::hash::BuildHasher;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// How long a finished operation keeps its full metadata: the 60-second admission window and
/// the 60-second replay window of its changes, plus a margin for the instant between the
/// index update and the change it emits.
pub(crate) const RECENT: Duration = Duration::from_secs(65);

/// A target as the index keeps it: a known kind as a static name, an id as its UUID when it is
/// one. Plain text only for anything else.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct CompactTarget {
    kind: Text,
    id: Id,
}
#[derive(Clone, PartialEq, Eq)]
enum Text {
    Known(&'static str),
    Other(Box<str>),
}
#[derive(Clone, PartialEq, Eq)]
enum Id {
    Uuid(Uuid),
    Other(Box<str>),
}
const KINDS: [&str; 8] = [
    "network",
    "resource",
    "component",
    "group",
    "binding",
    "scene",
    "service",
    "coordinator",
];
/// Target kinds whose removed records stay while an operation names them.
const HELD: [&str; 3] = ["group", "binding", "scene"];
const STATUSES: [&str; 7] = [
    "queued",
    "running",
    "succeeded",
    "failed",
    "unknown",
    "expired",
    "cancelled",
];
impl CompactTarget {
    pub fn new(target: &Target) -> Self {
        let kind = KINDS.iter().find(|k| **k == target.kind).map_or_else(
            || Text::Other(target.kind.as_str().into()),
            |k| Text::Known(k),
        );
        // Only the canonical text form round-trips through a UUID.
        let id = match target.id.parse::<Uuid>() {
            Ok(id) if id.to_string() == target.id => Id::Uuid(id),
            _ => Id::Other(target.id.as_str().into()),
        };
        Self { kind, id }
    }
    pub fn kind(&self) -> &str {
        match &self.kind {
            Text::Known(k) => k,
            Text::Other(k) => k,
        }
    }
    pub fn uuid(&self) -> Option<Uuid> {
        match self.id {
            Id::Uuid(id) => Some(id),
            Id::Other(_) => None,
        }
    }
    /// The target as the API names it.
    pub fn target(&self) -> Target {
        Target {
            kind: self.kind().to_owned(),
            id: match &self.id {
                Id::Uuid(id) => id.to_string(),
                Id::Other(id) => id.to_string(),
            },
        }
    }
    pub fn is(&self, target: &Target) -> bool {
        *self == Self::new(target)
    }
    /// Bytes owned outside the value: only a kind or ID kept as text.
    pub fn heap(&self) -> usize {
        (match &self.kind {
            Text::Known(_) => 0,
            Text::Other(kind) => kind.len(),
        }) + match &self.id {
            Id::Uuid(_) => 0,
            Id::Other(id) => id.len(),
        }
    }
}
pub(crate) struct Metadata {
    pub operation_id: Uuid,
    pub request_id: Uuid,
    pub principal_id: Arc<str>,
    pub request_hash: [u8; 32],
    pub target: CompactTarget,
    pub status: &'static str,
    updated_ms: i64,
    retain_until_ms: i64,
    /// When the index last changed this record.
    touched: Instant,
    /// A succeeded backup export: its receipt authorizes artifact downloads.
    pinned: bool,
    /// Submitted by the gateway's own automatic work; it retires as soon as it finishes.
    automatic: bool,
}
impl Metadata {
    pub fn previous(&self) -> Previous {
        Previous {
            operation_id: self.operation_id,
            status: self.status,
            request_hash: self.request_hash,
        }
    }
}
/// The operation an earlier request with the same principal and request ID admitted.
pub(crate) struct Previous {
    pub operation_id: Uuid,
    status: &'static str,
    request_hash: [u8; 32],
}
impl Previous {
    /// Read from its stored row: the request digest as hexadecimal text and the status.
    pub fn stored(operation_id: Uuid, hash: &str, status: &str) -> Option<Self> {
        let mut request_hash = [0; 32];
        hex::decode_to_slice(hash, &mut request_hash).ok()?;
        Some(Self {
            operation_id,
            status: STATUSES.iter().find(|s| **s == status).copied()?,
            request_hash,
        })
    }
    pub fn matches_hash(&self, hash: &str) -> bool {
        hex::decode(hash).is_ok_and(|v| v.as_slice() == self.request_hash)
    }
    pub fn receipt(&self) -> serde_json::Value {
        serde_json::json!({"operation_id":self.operation_id,"status":self.status,"status_url":format!("/api/v1/operations/{}",self.operation_id)})
    }
}
/// What the index knows about a principal's request ID.
pub(crate) enum Prior<'a> {
    Recent(&'a Metadata),
    /// A retired operation may hold it: its stored row answers.
    Stored,
    Unused,
}
/// A retained operation outside the recent window: enough to find its request, expire it and
/// answer its status. 40 bytes.
#[derive(Clone, Copy)]
struct Retired {
    /// Keyed hash of the principal and request ID.
    key: u64,
    id: Uuid,
    updated_ms: i64,
    status: u8,
}
#[derive(Default)]
pub(crate) struct Log {
    records: BTreeMap<Uuid, Metadata>,
    requests: BTreeMap<(Arc<str>, Uuid), Uuid>,
    active: BTreeMap<Uuid, Operation>,
    principals: BTreeMap<String, std::sync::Weak<str>>,
    /// Sorted by key, so an admission finds an earlier use of its request ID in logarithmic
    /// time. Keys are hashed per process, so request IDs cannot be chosen to collide; a
    /// collision only costs one stored-row read.
    retired: Vec<Retired>,
    /// Group, binding and scene targets of retired operations, with the latest update among
    /// them: a removed record stays while an operation names it.
    holds: BTreeMap<Uuid, i64>,
    keys: std::hash::RandomState,
    /// Automatic operations that finished since the last [`Log::retire`].
    automatic_finished: usize,
}
fn updated_ms(op: &Operation) -> i64 {
    chrono::DateTime::parse_from_rfc3339(&op.updated_at).map_or(i64::MAX, |v| v.timestamp_millis())
}
fn status(op: &Operation) -> &'static str {
    STATUSES
        .iter()
        .find(|s| **s == op.status)
        .copied()
        .unwrap_or("unknown")
}
/// The position of one of [`STATUSES`].
fn status_index(status: &str) -> u8 {
    STATUSES
        .iter()
        .position(|s| *s == status)
        .and_then(|index| u8::try_from(index).ok())
        .expect("statuses come from the status list")
}
fn pinned(op: &Operation) -> bool {
    op.action == "network.backup.export" && op.status == "succeeded"
}
impl Log {
    /// What the index holds: its records, request keys, principal names, retired entries and
    /// holds, and the active operations. Map nodes are left out.
    pub fn held(&self, seen: &mut crate::held_bytes::Seen) -> usize {
        use crate::held_bytes::Held;
        use std::mem::size_of;
        let records: usize = self
            .records
            .values()
            .map(|m| size_of::<Uuid>() + size_of::<Metadata>() + m.target.heap())
            .sum();
        let requests = self.requests.len() * (size_of::<(Arc<str>, Uuid)>() + size_of::<Uuid>());
        // Each name is held twice: as the map key and in the allocation records share.
        let principals: usize = self
            .principals
            .keys()
            .map(|name| {
                size_of::<String>()
                    + size_of::<std::sync::Weak<str>>()
                    + 2 * size_of::<usize>()
                    + 2 * name.len()
            })
            .sum();
        let retired = self.retired.capacity() * size_of::<Retired>();
        let holds = self.holds.len() * (size_of::<Uuid>() + size_of::<i64>());
        records + requests + principals + retired + holds + self.active.held(seen)
    }
    fn key(&self, principal: &str, request: Uuid) -> u64 {
        self.keys.hash_one((principal, request))
    }
    pub fn insert(&mut self, id: Uuid, op: Operation) {
        if !self.records.contains_key(&id) {
            // A retired operation changed again becomes recent.
            let key = self.key(&op.principal_id, op.request_id);
            let start = self.retired.partition_point(|r| r.key < key);
            if let Some(offset) = self.retired[start..]
                .iter()
                .take_while(|r| r.key == key)
                .position(|r| r.id == id)
            {
                self.retired.remove(start + offset);
            }
        }
        let principal = self
            .principals
            .get(&op.principal_id)
            .and_then(std::sync::Weak::upgrade)
            .unwrap_or_else(|| {
                let shared: Arc<str> = op.principal_id.as_str().into();
                self.principals.retain(|_, v| v.strong_count() > 0);
                self.principals
                    .insert(op.principal_id.clone(), Arc::downgrade(&shared));
                shared
            });
        let status = status(&op);
        let automatic = self.records.get(&id).is_some_and(|m| m.automatic);
        if automatic && !op.active() {
            self.automatic_finished += 1;
        }
        let mut hash = [0; 32];
        hex::decode_to_slice(&op.request_hash, &mut hash).expect("validated operation hash");
        let pinned = pinned(&op);
        // The receipt owns the immutable network/owner association for downloads.
        // Keep it for the artifact lifetime, within the existing operation quota.
        let retain_until_ms = if pinned {
            op.result
                .as_ref()
                .and_then(|r| r["artifact"]["expires_at"].as_str())
                .and_then(|v| chrono::DateTime::parse_from_rfc3339(v).ok())
                .map_or(0, |v| v.timestamp_millis())
        } else {
            0
        };
        self.requests.insert((principal.clone(), op.request_id), id);
        self.records.insert(
            id,
            Metadata {
                operation_id: id,
                request_id: op.request_id,
                principal_id: principal,
                request_hash: hash,
                target: CompactTarget::new(&op.target),
                status,
                updated_ms: updated_ms(&op),
                retain_until_ms,
                touched: Instant::now(),
                pinned,
                automatic,
            },
        );
        if op.active() {
            self.active.insert(id, op);
        } else {
            self.active.remove(&id);
        }
    }
    /// An operation read from storage at startup. A finished one is retired at once: no
    /// change of it can be replayed in a new process, and a retried request finds it through
    /// its stored row. Call [`Log::loaded`] after the last one.
    pub fn insert_stored(&mut self, id: Uuid, op: Operation) {
        if op.active() || pinned(&op) {
            return self.insert(id, op);
        }
        let updated_ms = updated_ms(&op);
        self.hold(&CompactTarget::new(&op.target), updated_ms);
        let entry = Retired {
            key: self.key(&op.principal_id, op.request_id),
            id,
            updated_ms,
            status: status_index(status(&op)),
        };
        self.retired.push(entry);
    }
    pub fn loaded(mut self) -> Self {
        self.retired.sort_unstable_by_key(|r| r.key);
        self
    }
    fn hold(&mut self, target: &CompactTarget, updated_ms: i64) {
        if HELD.contains(&target.kind())
            && let Some(id) = target.uuid()
        {
            let latest = self.holds.entry(id).or_insert(updated_ms);
            *latest = (*latest).max(updated_ms);
        }
    }
    /// The gateway submitted this operation for itself: it skips the recent window.
    pub fn mark_automatic(&mut self, id: Uuid) {
        if let Some(metadata) = self.records.get_mut(&id) {
            metadata.automatic = true;
        }
    }
    /// Automatic operations that finished since the last [`Log::retire`], which moves them to
    /// their compact entries.
    pub fn automatic_finished(&self) -> usize {
        self.automatic_finished
    }
    /// Moves finished operations whose recent window has passed, and finished automatic ones,
    /// to their compact entries.
    pub fn retire(&mut self) {
        self.automatic_finished = 0;
        let due = self
            .records
            .values()
            .filter(|m| {
                !m.pinned
                    && !self.active.contains_key(&m.operation_id)
                    && (m.automatic || m.touched.elapsed() >= RECENT)
            })
            .map(|m| m.operation_id)
            .collect::<Vec<_>>();
        if due.is_empty() {
            return;
        }
        for id in due {
            let Some(m) = self.records.remove(&id) else {
                continue;
            };
            self.requests
                .remove(&(m.principal_id.clone(), m.request_id));
            self.hold(&m.target, m.updated_ms);
            let entry = Retired {
                key: self.key(&m.principal_id, m.request_id),
                id,
                updated_ms: m.updated_ms,
                status: status_index(m.status),
            };
            self.retired.push(entry);
        }
        self.retired.sort_unstable_by_key(|r| r.key);
    }
    /// Every retained operation, recent or retired.
    pub fn len(&self) -> usize {
        self.records.len() + self.retired.len()
    }
    pub fn get(&self, id: &Uuid) -> Option<&Operation> {
        self.active.get(id)
    }
    pub fn get_mut(&mut self, id: &Uuid) -> Option<&mut Operation> {
        self.active.get_mut(id)
    }
    pub fn values(&self) -> impl Iterator<Item = &Operation> {
        self.active.values()
    }
    /// Metadata of a recent operation: running, changed within [`RECENT`] or a pinned
    /// backup export receipt.
    pub fn metadata(&self, id: &Uuid) -> Option<&Metadata> {
        self.records.get(id)
    }
    /// Whether the operation is retained but no longer recent: its row holds everything.
    pub fn is_retired(&self, id: &Uuid) -> bool {
        !self.records.contains_key(id) && self.retired.iter().any(|r| r.id == *id)
    }
    /// The status of any retained operation.
    pub fn status(&self, id: &Uuid) -> Option<&'static str> {
        self.records.get(id).map(|m| m.status).or_else(|| {
            self.retired
                .iter()
                .find(|r| r.id == *id)
                .map(|r| STATUSES[usize::from(r.status)])
        })
    }
    /// Recent and retired operation IDs, sorted.
    pub fn ids(&self) -> Vec<Uuid> {
        let mut ids = self
            .records
            .keys()
            .copied()
            .chain(self.retired.iter().map(|r| r.id))
            .collect::<Vec<_>>();
        ids.sort_unstable();
        ids
    }
    pub fn find(&self, principal: &str, request: Uuid) -> Prior<'_> {
        // At most one tiny temporary Arc is needed; principal storage is shared
        // by the retained index. Lookup is logarithmic, never a history scan.
        if let Some(metadata) = self
            .requests
            .get(&(Arc::<str>::from(principal), request))
            .and_then(|id| self.records.get(id))
        {
            return Prior::Recent(metadata);
        }
        let key = self.key(principal, request);
        let start = self.retired.partition_point(|r| r.key < key);
        if self.retired.get(start).is_some_and(|r| r.key == key) {
            Prior::Stored
        } else {
            Prior::Unused
        }
    }
    /// The status of the operation a principal's request ID admitted, for automatic work that
    /// follows its own requests: from the index while recent, otherwise from the one retired
    /// entry with its key (none when keys collide, which the caller treats as failed).
    pub fn request_status(&self, principal: &str, request: Uuid) -> Option<&'static str> {
        if let Prior::Recent(metadata) = self.find(principal, request) {
            return Some(metadata.status);
        }
        let key = self.key(principal, request);
        let start = self.retired.partition_point(|r| r.key < key);
        let mut entries = self.retired[start..].iter().take_while(|r| r.key == key);
        match (entries.next(), entries.next()) {
            (Some(entry), None) => Some(STATUSES[usize::from(entry.status)]),
            _ => None,
        }
    }
    /// Removes the given operations from the index.
    pub fn remove(&mut self, ids: &BTreeSet<Uuid>) {
        for id in ids {
            if let Some(op) = self.records.remove(id) {
                self.requests.remove(&(op.principal_id, op.request_id));
            }
            self.active.remove(id);
        }
        self.retired.retain(|r| !ids.contains(&r.id));
        // After a burst expires, the entries return to the room the rest need.
        if self.retired.capacity() > 2 * self.retired.len() + 64 {
            self.retired.shrink_to_fit();
        }
    }
    /// Terminal records last updated before `cutoff` and retained no longer.
    pub fn expired(&self, cutoff: i64, now: i64) -> Vec<Uuid> {
        self.records
            .values()
            .filter(|m| {
                !self.active.contains_key(&m.operation_id)
                    && m.updated_ms < cutoff
                    && m.retain_until_ms <= now
            })
            .map(|m| m.operation_id)
            .chain(
                self.retired
                    .iter()
                    .filter(|r| r.updated_ms < cutoff)
                    .map(|r| r.id),
            )
            .collect()
    }
    /// Forgets holds whose operations were all last updated before `cutoff`, so expired.
    pub fn release_holds(&mut self, cutoff: i64) {
        self.holds.retain(|_, updated| *updated >= cutoff);
    }
    /// UUIDs of the retained operations' targets that keep removed records: every target of
    /// a recent operation, and the group, binding and scene targets of retired ones.
    pub fn targets(&self) -> BTreeSet<Uuid> {
        self.records
            .values()
            .filter_map(|o| o.target.uuid())
            .chain(self.holds.keys().copied())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn op(target: Target, status: &str, updated_at: &str) -> Operation {
        let mut op: Operation = serde_json::from_value(serde_json::json!({"operation_id":Uuid::new_v4(),"request_id":Uuid::new_v4(),
            "target":target,"action":"switch.set","status":status,"created_at":updated_at,"updated_at":updated_at,
            "deadline":updated_at,"state_expectations":[],"evidence":[],"outcomes":[]}))
        .unwrap();
        op.principal_id = "admin".into();
        op.request_hash = "00".repeat(32);
        op
    }
    fn ms(at: &str) -> i64 {
        chrono::DateTime::parse_from_rfc3339(at)
            .unwrap()
            .timestamp_millis()
    }
    /// Makes every recent record due for retirement.
    fn age(log: &mut Log) {
        for m in log.records.values_mut() {
            m.touched = Instant::now() - RECENT;
        }
    }
    #[test]
    fn compact_targets_keep_what_the_api_names() {
        for (kind, id) in [
            ("network", Uuid::new_v4().to_string()),
            ("service", "daemon".to_owned()),
            ("future_kind", Uuid::new_v4().to_string()),
            // A non-canonical UUID spelling stays text, as given.
            ("resource", Uuid::new_v4().to_string().to_uppercase()),
        ] {
            let target = Target {
                kind: kind.into(),
                id,
            };
            let compact = CompactTarget::new(&target);
            assert!(compact.is(&target));
            assert_eq!(compact.target(), target);
        }
    }
    #[test]
    fn expiry_selects_records_by_update_time_and_follows_updates() {
        let mut log = Log::default();
        let target = Target {
            kind: "network".into(),
            id: Uuid::new_v4().to_string(),
        };
        let old = op(target.clone(), "succeeded", "2026-01-01T00:00:00Z");
        let new = op(target.clone(), "succeeded", "2026-01-01T02:00:00Z");
        let running = op(target, "running", "2026-01-01T00:00:00Z");
        let (o, n, r) = (old.operation_id, new.operation_id, running.operation_id);
        log.insert(o, old.clone());
        log.insert(n, new);
        log.insert(r, running);
        let cutoff = ms("2026-01-01T01:00:00Z");
        assert_eq!(log.expired(cutoff, cutoff), vec![o]);
        // An update moves the record out of the expired range, retired or recent.
        age(&mut log);
        log.retire();
        assert_eq!(log.expired(cutoff, cutoff), vec![o]);
        let mut updated = old;
        updated.updated_at = "2026-01-01T03:00:00Z".into();
        log.insert(o, updated);
        assert!(log.expired(cutoff, cutoff).is_empty());
        assert_eq!(log.len(), 3);
        log.remove(&BTreeSet::from([o, n]));
        assert_eq!(log.len(), 1);
        assert_eq!(log.status(&r), Some("running"));
        assert!(log.status(&o).is_none());
    }
    #[test]
    fn finished_automatic_operations_retire_at_once_and_their_status_stays_findable() {
        let mut log = Log::default();
        let target = Target {
            kind: "component".into(),
            id: Uuid::new_v4().to_string(),
        };
        let automatic = op(target.clone(), "queued", "2026-01-01T00:00:00Z");
        let client = op(target, "succeeded", "2026-01-01T00:00:00Z");
        let (a, c) = (automatic.operation_id, client.operation_id);
        let request = automatic.request_id;
        log.insert(a, automatic.clone());
        log.mark_automatic(a);
        log.insert(c, client);
        // Running, it stays recent and counts nothing.
        assert_eq!(log.automatic_finished(), 0);
        log.retire();
        assert!(log.metadata(&a).is_some());
        let mut done = automatic;
        done.status = "succeeded".into();
        log.insert(a, done);
        assert_eq!(log.automatic_finished(), 1);
        log.retire();
        assert_eq!(log.automatic_finished(), 0);
        // The automatic operation left the recent index at once; the client's waits out its
        // window. Both stay retained, and the request still finds the automatic one's status.
        assert!(log.metadata(&a).is_none() && log.is_retired(&a));
        assert!(log.metadata(&c).is_some());
        assert_eq!(log.request_status("admin", request), Some("succeeded"));
        assert_eq!(log.len(), 2);
    }
    #[test]
    fn finished_operations_retire_after_the_recent_window_and_stay_findable() {
        let mut log = Log::default();
        let group = Uuid::new_v4();
        let finished = op(
            Target {
                kind: "group".into(),
                id: group.to_string(),
            },
            "failed",
            "2026-01-01T00:00:00Z",
        );
        let running = op(
            Target {
                kind: "network".into(),
                id: Uuid::new_v4().to_string(),
            },
            "running",
            "2026-01-01T00:00:00Z",
        );
        let (f, r) = (finished.operation_id, running.operation_id);
        let (request, other) = (finished.request_id, running.request_id);
        log.insert(f, finished.clone());
        log.insert(r, running);
        // Within the window nothing retires.
        log.retire();
        assert!(matches!(log.find("admin", request), Prior::Recent(m) if m.operation_id == f));
        assert!(log.metadata(&f).is_some());
        age(&mut log);
        log.retire();
        // The finished one keeps only its compact entry; the running one stays whole.
        assert!(log.metadata(&f).is_none());
        assert!(log.is_retired(&f));
        assert!(!log.is_retired(&r));
        assert!(matches!(log.find("admin", other), Prior::Recent(_)));
        assert!(matches!(log.find("admin", request), Prior::Stored));
        // The same request ID of another principal, and another request ID, are unused.
        assert!(matches!(log.find("operator", request), Prior::Unused));
        assert!(matches!(log.find("admin", Uuid::new_v4()), Prior::Unused));
        assert_eq!(log.status(&f), Some("failed"));
        assert_eq!(log.len(), 2);
        assert_eq!(log.ids(), {
            let mut ids = vec![f, r];
            ids.sort_unstable();
            ids
        });
        // The retired operation still holds its removed group until it expires.
        assert!(log.targets().contains(&group));
        log.release_holds(ms("2026-01-01T00:00:00Z"));
        assert!(log.targets().contains(&group));
        log.release_holds(ms("2026-01-01T00:00:00Z") + 1);
        assert!(!log.targets().contains(&group));
        // A retired operation that changes again is recent again, once.
        let mut changed = finished;
        changed.status = "unknown".into();
        log.insert(f, changed);
        assert_eq!(log.len(), 2);
        assert!(!log.is_retired(&f));
        assert!(matches!(log.find("admin", request), Prior::Recent(m) if m.status == "unknown"));
    }
    #[test]
    fn stored_operations_load_retired_except_running_ones_and_export_receipts() {
        let mut log = Log::default();
        let network = Target {
            kind: "network".into(),
            id: Uuid::new_v4().to_string(),
        };
        let finished = op(network.clone(), "succeeded", "2026-01-01T00:00:00Z");
        let queued = op(network.clone(), "queued", "2026-01-01T00:00:00Z");
        let mut export = op(network, "succeeded", "2026-01-01T00:00:00Z");
        export.action = "network.backup.export".into();
        export.result = Some(serde_json::json!({"artifact":{"expires_at":"2026-01-02T00:00:00Z"}}));
        let ids = [
            finished.operation_id,
            queued.operation_id,
            export.operation_id,
        ];
        let requests = [finished.request_id, queued.request_id, export.request_id];
        for op in [finished, queued, export] {
            log.insert_stored(op.operation_id, op);
        }
        let mut log = log.loaded();
        assert!(log.is_retired(&ids[0]));
        assert!(log.get(&ids[1]).is_some());
        assert!(
            log.metadata(&ids[2])
                .is_some_and(|m| m.status == "succeeded")
        );
        assert!(matches!(log.find("admin", requests[0]), Prior::Stored));
        // The export receipt is kept for its artifact's lifetime, not retired.
        age(&mut log);
        log.retire();
        assert!(log.metadata(&ids[2]).is_some());
        let day = ms("2026-01-01T12:00:00Z");
        assert_eq!(log.expired(day, day), vec![ids[0]]);
        let later = ms("2026-01-02T00:00:01Z");
        let mut expired = log.expired(later, later);
        expired.sort_unstable();
        let mut expected = vec![ids[0], ids[2]];
        expected.sort_unstable();
        assert_eq!(expired, expected);
    }
    #[test]
    fn retired_entries_give_back_their_room_when_a_burst_expires() {
        let target = Target {
            kind: "network".into(),
            id: Uuid::new_v4().to_string(),
        };
        let mut log = Log::default();
        let mut ids = BTreeSet::new();
        for _ in 0..1000 {
            let op = op(target.clone(), "succeeded", "2026-01-01T00:00:00Z");
            ids.insert(op.operation_id);
            log.insert_stored(op.operation_id, op);
        }
        let mut log = log.loaded();
        assert!(log.retired.capacity() >= 1000);
        let kept = *ids.iter().next().unwrap();
        ids.remove(&kept);
        log.remove(&ids);
        assert_eq!(log.len(), 1);
        assert!(log.is_retired(&kept));
        assert!(
            log.retired.capacity() <= 2 + 64,
            "{}",
            log.retired.capacity()
        );
    }
    #[test]
    fn stored_requests_decode_their_digest_and_status() {
        let id = Uuid::new_v4();
        let previous = Previous::stored(id, &"ab".repeat(32), "cancelled").unwrap();
        assert!(previous.matches_hash(&"AB".repeat(32)));
        assert!(!previous.matches_hash(&"ac".repeat(32)));
        assert_eq!(previous.receipt()["status"], "cancelled");
        assert_eq!(previous.receipt()["operation_id"], id.to_string());
        assert!(Previous::stored(id, "ab", "cancelled").is_none());
        assert!(Previous::stored(id, &"ab".repeat(32), "done").is_none());
    }
}
