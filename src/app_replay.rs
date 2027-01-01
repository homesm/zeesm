//! Replay keeps each change as the text the wire carries, with the few fields that decide who
//! may see it. Its budget charges each change what its decoded form would own (or its text,
//! when that is larger) plus spare queue storage, so the history it keeps is as deep as with
//! decoded entries while the memory it holds is less.
//!
//! The ring keeps changes only while a client follows the stream (a WebSocket connection or
//! an MQTT network worker, counted by [`App::follow`]) or read it within [`RETENTION`]: with
//! nobody to resume, it holds nothing. A cursor from before then finds expired history and
//! takes a snapshot, as after any expiry.
use super::*;
use crate::operation_log::CompactTarget;
use std::sync::{
    Arc,
    atomic::{AtomicU64, AtomicUsize, Ordering},
};
const RETENTION: std::time::Duration = std::time::Duration::from_secs(60);
/// One retained change. Delivery parses the text it was encoded to once, at emission.
pub(super) struct Recorded {
    sequence: u64,
    created: Instant,
    /// The resource that owns the changed component, a lookup hint (see [`Change`]).
    pub(super) owner_resource: Option<Uuid>,
    kind: Kind,
    target: CompactTarget,
    /// For an operation change: the operation, whose principal decides who sees it.
    pub(super) operation: Option<Uuid>,
    text: Box<str>,
    /// What the ring's byte budget charges for this entry.
    charge: usize,
}
enum Kind {
    Known(&'static str),
    Other(Box<str>),
}
impl Recorded {
    pub(super) fn sequence(&self) -> u64 {
        self.sequence
    }
    pub(super) fn kind(&self) -> &str {
        match &self.kind {
            Kind::Known(kind) => kind,
            Kind::Other(kind) => kind,
        }
    }
    pub(super) fn target(&self) -> &CompactTarget {
        &self.target
    }
    /// The change as the wire carries it.
    pub(super) fn text(&self) -> &str {
        &self.text
    }
}
pub(super) struct Ring {
    entries: VecDeque<Recorded>,
    heap: usize,
    heap_limit: usize,
    item_limit: usize,
    /// Clients following the stream now.
    followers: Arc<AtomicUsize>,
    /// When a client last read the stream.
    last_read: AtomicU64,
    /// When the ring was made; `last_read` counts from it.
    created: Instant,
}
impl Ring {
    pub(super) fn new(followers: Arc<AtomicUsize>) -> Self {
        let (item_limit, bytes) = (8192, 8 * 1024 * 1024);
        Self {
            entries: VecDeque::new(),
            heap: 0,
            item_limit,
            // Charge the largest possible backing buffer even before it grows. Allocation is lazy.
            heap_limit: bytes - item_limit * std::mem::size_of::<Recorded>(),
            followers,
            last_read: AtomicU64::new(0),
            created: Instant::now(),
        }
    }
    /// A client read the stream; changes are kept for [`RETENTION`] after. The time is kept
    /// as milliseconds after `created` plus one (zero: never read), atomic so that the actor
    /// stays shareable across its awaits.
    pub(super) fn read(&self) {
        let millis = u64::try_from(self.created.elapsed().as_millis()).unwrap_or(u64::MAX - 1);
        self.last_read.store(millis + 1, Ordering::Relaxed);
    }
    /// Whether a client may still ask for a change pushed now.
    fn wanted(&self) -> bool {
        let read = self.last_read.load(Ordering::Relaxed);
        self.followers.load(Ordering::Relaxed) > 0
            || read != 0
                && self
                    .created
                    .elapsed()
                    .saturating_sub(std::time::Duration::from_millis(read - 1))
                    < RETENTION
    }
    fn pop(&mut self) {
        if let Some(entry) = self.entries.pop_front() {
            self.heap -= entry.charge;
        }
    }
    /// Bytes the ring holds now: its entry slots and what each entry owns. Its budget charges
    /// entries more (see [`Self::decoded`]).
    pub(super) fn held(&self) -> usize {
        self.entries.capacity() * std::mem::size_of::<Recorded>()
            + self.entries.iter().map(Self::owned).sum::<usize>()
    }
    /// Bytes an entry owns beyond its slot.
    fn owned(entry: &Recorded) -> usize {
        entry.text.len()
            + match &entry.kind {
                Kind::Known(_) => 0,
                Kind::Other(kind) => kind.len(),
            }
            + entry.target.heap()
    }
    /// What a change costs as its decoded form: its strings and its JSON tree with spare
    /// node capacity. Charging this rather than the smaller text keeps the ring's depth, and
    /// so the history a reconnecting client can resume from, what it was with decoded
    /// entries, while the memory held per entry is less.
    fn decoded(change: &Change) -> usize {
        change.cursor.seq.capacity()
            + change.kind.capacity()
            + change.target.kind.capacity()
            + change.target.id.capacity()
            + change.observed_at.capacity()
            + scheduling::value_cost(&change.data)
    }
    /// Publish one change directly into the bounded ring. Callers can borrow
    /// inventory independently; a network-sized temporary event list is unnecessary.
    pub(super) fn emit(
        &mut self,
        epoch: Uuid,
        sequence: &mut u64,
        kind: &str,
        target: Target,
        data: Value,
        owner_resource: Option<Uuid>,
    ) {
        *sequence += 1;
        self.push(Change {
            owner_resource,
            cursor: Cursor {
                epoch,
                seq: sequence.to_string(),
            },
            kind: kind.into(),
            target,
            data,
            observed_at: now(),
        });
    }
    pub(super) fn push(&mut self, change: Change) {
        if !self.wanted() {
            // Nobody can resume from these changes: release them and their buffer.
            if self.entries.capacity() > 0 {
                self.entries = VecDeque::new();
                self.heap = 0;
            }
            return;
        }
        let operation = (change.kind == "operation")
            .then(|| change.data["operation_id"].as_str()?.parse::<Uuid>().ok())
            .flatten();
        let sequence = change
            .cursor
            .seq
            .parse()
            .expect("actor sequence is numeric");
        let Ok(text) = serde_json::to_string(&change) else {
            // A change that cannot be encoded cannot be replayed: drop the history before it,
            // as for one too large, so a reader sees a gap rather than a silent loss.
            self.entries.clear();
            self.heap = 0;
            return;
        };
        let decoded = Self::decoded(&change);
        let mut entry = Recorded {
            sequence,
            created: Instant::now(),
            owner_resource: change.owner_resource,
            kind: crate::schema::websocket::CHANGE_KINDS
                .iter()
                .find(|kind| **kind == change.kind)
                .map_or_else(
                    || Kind::Other(change.kind.as_str().into()),
                    |kind| Kind::Known(kind),
                ),
            target: CompactTarget::new(&change.target),
            operation,
            text: text.into_boxed_str(),
            charge: 0,
        };
        // Escaped text can outgrow the decoded estimate; the charge always covers what is held.
        entry.charge = decoded.max(Self::owned(&entry));
        let heap = entry.charge;
        if heap > self.heap_limit {
            // Retaining older records across a dropped change would falsely promise replay continuity.
            self.entries.clear();
            self.heap = 0;
            return;
        }
        while self.entries.len() >= self.item_limit
            || self.heap + heap > self.heap_limit
            || self
                .entries
                .front()
                .is_some_and(|entry| entry.created.elapsed() >= RETENTION)
        {
            self.pop();
        }
        // A burst, as when the devices are first read, leaves a buffer many times what the changes
        // of a quiet minute need.
        if self.entries.capacity() > 64 && self.entries.len() * 8 < self.entries.capacity() {
            self.entries.shrink_to(self.entries.len() * 2);
        }
        self.entries.push_back(entry);
        self.heap += heap;
    }
    pub(super) fn iter(&self) -> impl Iterator<Item = &Recorded> {
        self.entries
            .iter()
            .filter(|entry| entry.created.elapsed() < RETENTION)
    }
    pub(super) fn after(&self, sequence: u64) -> impl Iterator<Item = &Recorded> {
        // Actor sequence numbers are monotonic even when capacity/expiry evicts a prefix.
        let first = self
            .entries
            .partition_point(|entry| entry.sequence <= sequence);
        self.entries
            .range(first..)
            .filter(|entry| entry.created.elapsed() < RETENTION)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// A ring a client follows, as the bounds tests need.
    fn followed() -> Ring {
        Ring::new(Arc::new(AtomicUsize::new(1)))
    }
    #[test]
    fn the_ring_keeps_changes_only_while_a_client_follows_or_read_recently() {
        let followers = Arc::new(AtomicUsize::new(0));
        let mut ring = Ring::new(followers.clone());
        // Nobody follows and nobody has read: nothing is kept.
        ring.push(change(1, json!({"on": true})));
        assert_eq!(ring.entries.len(), 0);
        assert_eq!(ring.heap, 0);
        // A reader keeps the changes after its read for the retention window.
        ring.read();
        ring.push(change(2, json!({"on": false})));
        assert_eq!(
            ring.after(1).map(Recorded::sequence).collect::<Vec<_>>(),
            [2]
        );
        // The read was longer ago than the window.
        ring.created = Instant::now().checked_sub(RETENTION * 2).unwrap();
        // Its window has passed: the next change releases the history and its buffer.
        ring.push(change(3, json!({"on": true})));
        assert_eq!(
            (ring.entries.len(), ring.entries.capacity(), ring.heap),
            (0, 0, 0)
        );
        // A follower keeps changes however long ago anyone read.
        followers.store(1, Ordering::Relaxed);
        ring.push(change(4, json!({"on": false})));
        ring.push(change(5, json!({"on": true})));
        assert_eq!(
            ring.after(3).map(Recorded::sequence).collect::<Vec<_>>(),
            [4, 5]
        );
        followers.store(0, Ordering::Relaxed);
        ring.push(change(6, json!({"on": false})));
        assert!(ring.iter().next().is_none());
    }
    fn change(seq: u64, data: Value) -> Change {
        Change {
            owner_resource: None,
            cursor: Cursor {
                epoch: Uuid::nil(),
                seq: seq.to_string(),
            },
            kind: "state".into(),
            target: Target {
                kind: "component".into(),
                id: Uuid::nil().to_string(),
            },
            data,
            observed_at: now(),
        }
    }
    #[test]
    fn replay_bounds_owned_heap_and_preserves_gap_semantics_after_loss_and_expiry() {
        let mut ring = followed();
        for seq in 0..10000 {
            ring.push(change(seq, json!({"expanded":vec![json!({}); 20]})));
            assert!(ring.heap <= ring.heap_limit);
            assert!(ring.entries.capacity() <= ring.item_limit);
        }
        assert!(ring.entries.len() < ring.item_limit);
        let seqs = ring.iter().map(Recorded::sequence).collect::<Vec<_>>();
        assert!(seqs.windows(2).all(|p| p[1] == p[0] + 1));
        assert_eq!(seqs.last(), Some(&9999));
        assert_eq!(
            ring.after(9998).map(Recorded::sequence).collect::<Vec<_>>(),
            [9999]
        );
        assert!(ring.after(9999).next().is_none());
        assert_eq!(ring.after(0).count(), seqs.len());
        ring.push(change(10000, json!(vec![json!({}); 10000])));
        assert_eq!(ring.heap, 0);
        assert!(ring.iter().next().is_none());
        ring.push(change(10001, json!(true)));
        assert_eq!(ring.iter().next().unwrap().sequence(), 10001);
        ring.entries.front_mut().unwrap().created = Instant::now() - RETENTION;
        assert!(ring.iter().next().is_none());
        assert!(ring.after(10000).next().is_none());
        ring.push(change(10002, json!(false)));
        assert_eq!(ring.entries.len(), 1);
    }
    #[test]
    fn the_buffer_shrinks_after_a_burst_and_keeps_what_is_retained() {
        let mut ring = followed();
        for seq in 0..1000 {
            ring.push(change(seq, json!(true)));
        }
        let burst = ring.entries.capacity();
        assert!(burst >= 1000, "{burst}");
        // The burst's changes expire; the next one finds the buffer nearly empty.
        for entry in &mut ring.entries {
            entry.created = Instant::now().checked_sub(RETENTION * 2).unwrap();
        }
        ring.push(change(1000, json!(true)));
        ring.push(change(1001, json!(false)));
        assert!(ring.entries.capacity() < burst / 8);
        assert_eq!(
            ring.after(999).map(Recorded::sequence).collect::<Vec<_>>(),
            [1000, 1001]
        );
    }
    #[test]
    fn retained_text_is_the_wire_change_and_charges_its_bytes() {
        let mut ring = followed();
        let operation = Uuid::new_v4();
        let mut recorded = change(7, json!({"operation_id":operation,"status":"running"}));
        recorded.kind = "operation".into();
        recorded.owner_resource = Some(Uuid::new_v4());
        let wire = serde_json::to_value(&recorded).unwrap();
        // Capacities count, so the charge is taken from the very change pushed.
        let pushed = recorded.clone();
        let decoded = Ring::decoded(&pushed);
        ring.push(pushed);
        let entry = ring.iter().next().unwrap();
        // The text parses to exactly what the change serializes to; the hint stays out.
        assert_eq!(serde_json::from_str::<Value>(entry.text()).unwrap(), wire);
        assert!(!entry.text().contains("owner_resource"));
        assert_eq!(entry.owner_resource, recorded.owner_resource);
        assert_eq!(entry.operation, Some(operation));
        assert_eq!(entry.kind(), "operation");
        assert!(entry.target().is(&recorded.target));
        // The entry holds less than its decoded form, which is what the budget charges.
        assert!(entry.text().len() < decoded);
        assert_eq!(ring.heap, decoded);
        // Only operation changes name an operation.
        ring.push(change(8, json!({"operation_id":operation})));
        assert_eq!(ring.after(7).next().unwrap().operation, None);
    }
    #[test]
    fn text_that_outgrows_its_decoded_estimate_is_charged_as_held() {
        let mut ring = followed();
        // Control characters take six bytes each once escaped.
        let escaped = change(1, json!("\u{1}".repeat(4096)));
        let decoded = Ring::decoded(&escaped);
        ring.push(escaped);
        let held = ring.iter().next().unwrap().text().len();
        assert!(held > decoded, "{held} {decoded}");
        assert_eq!(ring.heap, held);
        ring.pop();
        assert_eq!(ring.heap, 0);
    }
}
