//! Recent daemon log lines in memory, for the logs API, the web UI and connectors.
//!
//! One process-wide ring keeps at most [`LINES`] lines and [`BYTES`] bytes: the largest backing
//! buffer it can grow to plus the text of every line. Nothing is allocated before the first
//! line. A line's text is cut at [`LINE_BYTES`] on a character boundary. The ring is a layer
//! under the same filter as standard error, so it receives exactly the events written there,
//! with two exceptions: an event carrying the first-start web UI setup code never enters it,
//! and the values of secret-like fields are replaced by `[redacted]`. Readers see lines by
//! network grant: lines outside any network only with whole-gateway access.
//!
//! Connectors read the ring through [`read`] (a cursor page under an [`Access`]) and wait for
//! new lines with [`subscribe`]; neither copies more than one bounded page.
use super::NetworkId;
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    fmt::{self, Write as _},
    sync::{Mutex, OnceLock},
};
use tracing::{
    Event, Level, Subscriber,
    field::{Field, Visit},
};
use tracing_subscriber::{
    layer::{Context, Layer},
    registry::LookupSpan,
};
use uuid::Uuid;

/// Lines kept at most.
pub const LINES: usize = 1024;
/// Bytes kept at most: the largest line buffer plus every line's text.
pub const BYTES: usize = 256 * 1024;
/// Longest text of one line; longer text is cut and marked truncated.
pub const LINE_BYTES: usize = 1024;
/// Text bytes left once the largest line buffer is charged.
const TEXT_BYTES: usize = BYTES - LINES * std::mem::size_of::<Line>();
/// Estimated JSON bytes of one line besides its message and target.
const ITEM_OVERHEAD: usize = 192;
const REDACTED: &str = "[redacted]";
/// Field name parts whose values never enter the ring.
const SECRET_PARTS: [&str; 12] = [
    "key",
    "keys",
    "password",
    "passphrase",
    "secret",
    "secrets",
    "token",
    "tokens",
    "credential",
    "credentials",
    "cookie",
    "csrf",
];

/// One retained log line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    /// Position in this process's log, from 1.
    pub seq: u64,
    pub at: chrono::DateTime<chrono::Utc>,
    pub level: Level,
    /// The module that logged the line.
    pub target: &'static str,
    /// The network whose task logged the line, or that the line names in its `network` field.
    pub network: Option<Uuid>,
    /// The message followed by its fields, at most [`LINE_BYTES`].
    pub message: Box<str>,
    pub truncated: bool,
}

/// Which lines a reader may see: `networks: None` is whole-gateway access, including lines
/// outside any network; a list allows only those networks' lines.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Access {
    pub networks: Option<Vec<Uuid>>,
}
impl Access {
    pub fn allows(&self, network: Option<Uuid>) -> bool {
        match &self.networks {
            None => true,
            Some(granted) => network.is_some_and(|n| granted.contains(&n)),
        }
    }
}
/// Logs require `diagnostics` and network-wide access: a principal restricted to devices may
/// not read lines about the rest of their network.
pub fn access(policy: &crate::permissions::Policy) -> crate::model::ApiResult<Access> {
    policy.require("diagnostics")?;
    if !policy.resources.is_empty() {
        return Err(crate::model::ApiError::new(
            403,
            "permission_denied",
            "logs require diagnostics access to whole networks",
        ));
    }
    Ok(Access {
        networks: (!policy.networks.is_empty()).then(|| policy.networks.clone()),
    })
}

/// A page request.
#[derive(Clone, Debug)]
pub struct Query {
    /// Lines after this sequence, oldest first; without it, the newest lines.
    pub after: Option<u64>,
    /// The log epoch `after` belongs to; another epoch reads from the oldest line with a gap.
    pub epoch: Option<Uuid>,
    /// The most verbose level included.
    pub level: Level,
    /// Only this network's lines.
    pub network: Option<Uuid>,
    pub limit: usize,
    /// Estimated JSON bytes of the page's lines.
    pub bytes: usize,
}
#[derive(Debug)]
pub struct Page {
    /// Random per process: sequences restart with a new epoch.
    pub epoch: Uuid,
    pub lines: Vec<Line>,
    /// The sequence to continue from: everything up to it was examined.
    pub next_after: u64,
    /// The oldest retained sequence, or the next one when nothing is retained.
    pub oldest: u64,
    /// The newest sequence logged, 0 before the first line.
    pub newest: u64,
    /// Lines after the requested position were evicted (or belong to another epoch).
    pub gap: bool,
    /// The page stopped at its item or byte limit; more matching lines follow.
    pub more: bool,
}
/// Current retention, for the runtime summary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Usage {
    pub lines: usize,
    /// Line buffer capacity plus line text.
    pub bytes: usize,
}

struct Ring {
    lines: VecDeque<Line>,
    text: usize,
    next: u64,
    epoch: Option<Uuid>,
}
impl Ring {
    const fn new() -> Self {
        Self {
            lines: VecDeque::new(),
            text: 0,
            next: 1,
            epoch: None,
        }
    }
    fn epoch(&mut self) -> Uuid {
        *self.epoch.get_or_insert_with(Uuid::new_v4)
    }
    fn push(
        &mut self,
        at: chrono::DateTime<chrono::Utc>,
        level: Level,
        target: &'static str,
        network: Option<Uuid>,
        text: Text,
    ) -> u64 {
        let message = text.buf.into_boxed_str();
        while self.lines.len() >= LINES || self.text + message.len() > TEXT_BYTES {
            let Some(old) = self.lines.pop_front() else {
                break;
            };
            self.text -= old.message.len();
        }
        let seq = self.next;
        self.next += 1;
        self.text += message.len();
        self.lines.push_back(Line {
            seq,
            at,
            level,
            target,
            network,
            message,
            truncated: text.truncated,
        });
        seq
    }
    fn usage(&self) -> Usage {
        Usage {
            lines: self.lines.len(),
            bytes: self.lines.capacity() * std::mem::size_of::<Line>() + self.text,
        }
    }
    fn read(&mut self, access: &Access, query: &Query) -> Page {
        let epoch = self.epoch();
        let oldest = self.lines.front().map_or(self.next, |l| l.seq);
        let newest = self.next - 1;
        let matches = |line: &Line| {
            line.level <= query.level
                && access.allows(line.network)
                && query.network.is_none_or(|n| line.network == Some(n))
        };
        let mut lines = Vec::new();
        let mut bytes = 0;
        let mut more = false;
        let fits = |line: &Line, count: usize, bytes: usize| {
            count < query.limit && bytes + line_bytes(line) <= query.bytes
        };
        let same_epoch = query.epoch.is_none_or(|e| e == epoch);
        let Some(after) = query.after.filter(|_| same_epoch) else {
            if query.after.is_none() {
                // The newest matching lines, still oldest first.
                for line in self.lines.iter().rev().filter(|l| matches(l)) {
                    if !fits(line, lines.len(), bytes) {
                        more = true;
                        break;
                    }
                    bytes += line_bytes(line);
                    lines.push(line.clone());
                }
                lines.reverse();
                return Page {
                    epoch,
                    lines,
                    next_after: newest,
                    oldest,
                    newest,
                    gap: false,
                    more,
                };
            }
            return self.forward(epoch, 0, true, matches, fits);
        };
        // A position beyond the newest line cannot come from this epoch's log.
        let gap = after > newest || after + 1 < oldest;
        self.forward(
            epoch,
            if after > newest { 0 } else { after },
            gap,
            matches,
            fits,
        )
    }
    fn forward(
        &self,
        epoch: Uuid,
        after: u64,
        gap: bool,
        matches: impl Fn(&Line) -> bool,
        fits: impl Fn(&Line, usize, usize) -> bool,
    ) -> Page {
        let oldest = self.lines.front().map_or(self.next, |l| l.seq);
        let newest = self.next - 1;
        let first = self.lines.partition_point(|l| l.seq <= after);
        let mut lines = Vec::new();
        let mut bytes = 0;
        let mut next_after = newest;
        let mut more = false;
        for line in self.lines.range(first..) {
            if !matches(line) {
                continue;
            }
            if !fits(line, lines.len(), bytes) {
                more = true;
                next_after = lines.last().map_or(line.seq - 1, |l: &Line| l.seq);
                break;
            }
            bytes += line_bytes(line);
            lines.push(line.clone());
        }
        Page {
            epoch,
            lines,
            next_after,
            oldest,
            newest,
            gap,
            more,
        }
    }
}
/// Estimated JSON bytes of one line in a page.
pub fn line_bytes(line: &Line) -> usize {
    ITEM_OVERHEAD + line.target.len() + json_len(&line.message)
}
/// Bytes of `text` as a JSON string body, including escapes.
fn json_len(text: &str) -> usize {
    text.bytes()
        .map(|b| match b {
            b'"' | b'\\' | b'\n' | b'\r' | b'\t' | 0x08 | 0x0c => 2,
            0..0x20 => 6,
            _ => 1,
        })
        .sum::<usize>()
        + 2
}

static RING: Mutex<Ring> = Mutex::new(Ring::new());
static FOLLOW: OnceLock<tokio::sync::watch::Sender<u64>> = OnceLock::new();

/// A page of lines visible under `access`. Copies at most one page while the ring is locked.
pub fn read(access: &Access, query: &Query) -> Page {
    RING.lock().unwrap().read(access, query)
}
/// Lines and bytes retained now.
pub fn usage() -> Usage {
    RING.lock().unwrap().usage()
}
/// The log epoch and its newest sequence: where a follower that wants only new lines starts.
pub fn position() -> (Uuid, u64) {
    let mut ring = RING.lock().unwrap();
    (ring.epoch(), ring.next - 1)
}
/// The newest sequence after each new line; a receiver wakes once per change, so a slow
/// reader sees one wake for many lines and reads them as one page.
pub fn subscribe() -> tokio::sync::watch::Receiver<u64> {
    FOLLOW
        .get_or_init(|| tokio::sync::watch::channel(0).0)
        .subscribe()
}
fn push(level: Level, target: &'static str, network: Option<Uuid>, text: Text) {
    let at = chrono::Utc::now();
    let seq = RING.lock().unwrap().push(at, level, target, network, text);
    if let Some(follow) = FOLLOW.get() {
        follow.send_replace(seq);
    }
}

/// The tracing layer that fills the ring; install it under the standard error filter.
pub struct Recent;
impl<S: Subscriber + for<'a> LookupSpan<'a>> Layer<S> for Recent {
    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        if let Some((network, text)) = format(event, &ctx) {
            let metadata = event.metadata();
            push(*metadata.level(), metadata.target(), network, text);
        }
    }
}
/// The line an event becomes, or `None` for an event that must not be retained.
fn format<S: Subscriber + for<'a> LookupSpan<'a>>(
    event: &Event<'_>,
    ctx: &Context<'_, S>,
) -> Option<(Option<Uuid>, Text)> {
    let mut visitor = Fields::default();
    event.record(&mut visitor);
    if visitor.excluded {
        return None;
    }
    let scoped = ctx.event_scope(event).and_then(|scope| {
        scope
            .into_iter()
            .find_map(|span| span.extensions().get::<NetworkId>().map(|n| n.0))
    });
    Some((scoped.or(visitor.network), visitor.text))
}

/// Text cut at [`LINE_BYTES`] on a character boundary. Once full it refuses further writes
/// with `fmt::Error`, which ends formatting of a long value early; `truncated` records it.
#[derive(Default)]
struct Text {
    buf: String,
    truncated: bool,
}
impl fmt::Write for Text {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if self.truncated {
            return Err(fmt::Error);
        }
        let room = LINE_BYTES - self.buf.len();
        if s.len() <= room {
            self.buf.push_str(s);
            return Ok(());
        }
        let mut cut = room;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        self.buf.push_str(&s[..cut]);
        self.truncated = true;
        Err(fmt::Error)
    }
}

#[derive(Default)]
struct Fields {
    text: Text,
    network: Option<Uuid>,
    excluded: bool,
}
fn contains(name: &str, part: &str) -> bool {
    name.as_bytes()
        .windows(part.len())
        .any(|w| w.eq_ignore_ascii_case(part.as_bytes()))
}
/// Field names whose values are secrets: install codes, setup codes, keys, passwords, tokens.
fn secret(name: &str) -> bool {
    contains(name, "install_code")
        || contains(name, "setup_code")
        || name
            .split(['_', '.', '-'])
            .any(|part| SECRET_PARTS.iter().any(|s| part.eq_ignore_ascii_case(s)))
}
impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        let name = field.name();
        if contains(name, "setup_code") {
            // The first-start setup code is logged to standard error only.
            self.excluded = true;
            return;
        }
        if name == "message" {
            if self.text.buf.is_empty() {
                // Formatting stops at the line limit; `truncated` already records it.
                let _ = write!(self.text, "{value:?}");
            } else {
                // Fields logged before the message follow it, as on standard error.
                let fields = std::mem::take(&mut self.text);
                let _ = write!(self.text, "{value:?} ");
                let _ = self.text.write_str(&fields.buf);
                self.text.truncated |= fields.truncated;
            }
            return;
        }
        let separator = if self.text.buf.is_empty() { "" } else { " " };
        let _ = write!(self.text, "{separator}{name}=");
        if secret(name) {
            let _ = self.text.write_str(REDACTED);
            return;
        }
        let start = self.text.buf.len();
        let _ = write!(self.text, "{value:?}");
        if name == "network" && !self.text.truncated {
            self.network = self.text.buf[start..].parse().ok();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tracing_subscriber::layer::SubscriberExt;

    fn text(message: &str) -> Text {
        let mut text = Text::default();
        let _ = text.write_str(message);
        text
    }
    fn query(after: Option<u64>) -> Query {
        Query {
            after,
            epoch: None,
            level: Level::TRACE,
            network: None,
            limit: 250,
            bytes: 240 * 1024,
        }
    }
    const ALL: Access = Access { networks: None };

    #[test]
    fn the_ring_keeps_the_newest_lines_within_its_line_and_byte_bounds() {
        let mut ring = Ring::new();
        for n in 0..3000 {
            let line = text(&format!("line {n}"));
            ring.push(chrono::Utc::now(), Level::INFO, "zeesm::app", None, line);
            assert!(ring.lines.len() <= LINES);
        }
        assert_eq!(ring.lines.len(), LINES);
        assert_eq!(ring.lines.front().unwrap().seq, 3000 - LINES as u64 + 1);
        assert_eq!(ring.lines.back().unwrap().seq, 3000);
        assert!(ring.usage().bytes <= BYTES, "{:?}", ring.usage());

        // Long lines reach the byte bound before the line bound.
        let mut ring = Ring::new();
        let long = "x".repeat(LINE_BYTES);
        for _ in 0..1000 {
            ring.push(
                chrono::Utc::now(),
                Level::INFO,
                "zeesm::app",
                None,
                text(&long),
            );
            assert!(ring.text <= TEXT_BYTES);
            assert!(ring.usage().bytes <= BYTES, "{:?}", ring.usage());
        }
        assert_eq!(ring.lines.len(), TEXT_BYTES / LINE_BYTES);
        assert_eq!(ring.lines.back().unwrap().seq, 1000);
        assert_eq!(
            ring.text,
            ring.lines.iter().map(|l| l.message.len()).sum::<usize>()
        );
    }
    #[test]
    fn long_text_is_cut_on_a_character_boundary_and_marked() {
        let mut long = Text::default();
        let source = format!("{}é tail", "a".repeat(LINE_BYTES - 1));
        assert!(long.write_str(&source).is_err());
        assert!(long.truncated);
        assert_eq!(long.buf.len(), LINE_BYTES - 1);
        assert!(long.buf.chars().all(|c| c == 'a'));
        assert!(long.write_str("more").is_err());
        let mut short = Text::default();
        assert!(short.write_str("fits").is_ok());
        assert!(!short.truncated);
    }
    #[test]
    fn pages_follow_a_cursor_report_eviction_and_respect_filters_and_grants() {
        let (home, attic) = (Uuid::new_v4(), Uuid::new_v4());
        let mut ring = Ring::new();
        for n in 1..=10u64 {
            let (level, network) = match n % 3 {
                0 => (Level::DEBUG, Some(home)),
                1 => (Level::INFO, Some(attic)),
                _ => (Level::WARN, None),
            };
            let line = text(&format!("line {n}"));
            ring.push(chrono::Utc::now(), level, "zeesm::test", network, line);
        }
        let seqs = |page: &Page| page.lines.iter().map(|l| l.seq).collect::<Vec<_>>();
        // The newest lines without a cursor, oldest first.
        let tail = ring.read(
            &ALL,
            &Query {
                limit: 3,
                ..query(None)
            },
        );
        assert_eq!(seqs(&tail), [8, 9, 10]);
        assert!(tail.more && !tail.gap);
        assert_eq!((tail.next_after, tail.oldest, tail.newest), (10, 1, 10));
        // Forward from a cursor, continuing where the limit stopped.
        let first = ring.read(
            &ALL,
            &Query {
                limit: 4,
                ..query(Some(2))
            },
        );
        assert_eq!(seqs(&first), [3, 4, 5, 6]);
        assert!(first.more && !first.gap);
        assert_eq!(first.next_after, 6);
        let rest = ring.read(&ALL, &query(Some(first.next_after)));
        assert_eq!(seqs(&rest), [7, 8, 9, 10]);
        assert!(!rest.more);
        assert_eq!(rest.next_after, 10);
        let caught_up = ring.read(&ALL, &query(Some(10)));
        assert!(caught_up.lines.is_empty() && !caught_up.gap && !caught_up.more);
        assert_eq!(caught_up.next_after, 10);
        // Level: warnings and errors only; network: one network's lines.
        let warnings = ring.read(
            &ALL,
            &Query {
                level: Level::WARN,
                ..query(Some(0))
            },
        );
        assert_eq!(seqs(&warnings), [2, 5, 8]);
        let homes = ring.read(
            &ALL,
            &Query {
                network: Some(home),
                ..query(Some(0))
            },
        );
        assert_eq!(seqs(&homes), [3, 6, 9]);
        // A grant to one network hides other networks and lines outside any network.
        let granted = Access {
            networks: Some(vec![attic]),
        };
        assert_eq!(seqs(&ring.read(&granted, &query(None))), [1, 4, 7, 10]);
        assert_eq!(seqs(&ring.read(&granted, &query(Some(4)))), [7, 10]);
        // The byte estimate bounds a page: two lines fit, the third does not.
        let two = 2 * line_bytes(&ring.lines[0]);
        let bounded = ring.read(
            &ALL,
            &Query {
                bytes: two,
                ..query(Some(0))
            },
        );
        assert_eq!(seqs(&bounded), [1, 2]);
        assert!(bounded.more);
        // Evicted lines after the cursor are a gap; another epoch's cursor is one too.
        for _ in 11..=(LINES as u64 + 20) {
            ring.push(
                chrono::Utc::now(),
                Level::INFO,
                "zeesm::test",
                None,
                text("later"),
            );
        }
        let evicted = ring.read(
            &ALL,
            &Query {
                limit: 1,
                ..query(Some(5))
            },
        );
        assert!(evicted.gap);
        assert_eq!(seqs(&evicted), [21]);
        let epoch = ring.epoch();
        let stale = ring.read(
            &ALL,
            &Query {
                epoch: Some(Uuid::new_v4()),
                limit: 1,
                ..query(Some(LINES as u64 + 19))
            },
        );
        assert!(stale.gap);
        assert_eq!(seqs(&stale), [21]);
        let current = ring.read(
            &ALL,
            &Query {
                epoch: Some(epoch),
                ..query(Some(LINES as u64 + 19))
            },
        );
        assert!(!current.gap);
        assert_eq!(seqs(&current), [LINES as u64 + 20]);
        // A cursor ahead of the log comes from an earlier process.
        let ahead = ring.read(
            &ALL,
            &Query {
                limit: 1,
                ..query(Some(1_000_000))
            },
        );
        assert!(ahead.gap);
        assert_eq!(seqs(&ahead), [21]);
    }

    /// Formats events like the ring layer, into a local list instead of the shared ring.
    /// A captured line: its network, text and whether it was cut.
    type Captured = (Option<Uuid>, String, bool);
    struct Capture(Arc<Mutex<Vec<Captured>>>);
    impl<S: Subscriber + for<'a> LookupSpan<'a>> Layer<S> for Capture {
        fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
            if let Some((network, text)) = format(event, &ctx) {
                self.0
                    .lock()
                    .unwrap()
                    .push((network, text.buf, text.truncated));
            }
        }
        fn on_new_span(
            &self,
            attrs: &tracing::span::Attributes<'_>,
            id: &tracing::span::Id,
            ctx: Context<'_, S>,
        ) {
            let mut visitor = super::super::Visitor(None);
            attrs.record(&mut visitor);
            if let (Some(network), Some(span)) = (visitor.0, ctx.span(id)) {
                span.extensions_mut().insert(NetworkId(network));
            }
        }
    }
    #[test]
    fn events_keep_their_network_and_never_carry_secrets() {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::registry().with(Capture(lines.clone()));
        let (home, named) = (Uuid::new_v4(), Uuid::new_v4());
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(setup_code = "ABCD-EFGH-JKLM", "web UI setup");
            tracing::info!(
                install_code = "83FED3407A939723A5C639B26916D505C3B5",
                network_key = "0x0102",
                password = "hunter22",
                token = 7,
                device = 12,
                "pairing"
            );
            tracing::warn!(network = %named, "outside a span");
            let span = super::super::span(home);
            let _entered = span.enter();
            tracing::debug!(action = "switch.set", "coordinator command dequeued");
            tracing::info!(network = %named, "the span's network wins");
        });
        let lines = lines.lock().unwrap();
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert!(
            lines
                .iter()
                .all(|(_, text, _)| !text.contains("ABCD-EFGH-JKLM"))
        );
        let (network, text, truncated) = &lines[0];
        assert_eq!(*network, None);
        assert_eq!(
            text,
            "pairing install_code=[redacted] network_key=[redacted] password=[redacted] token=[redacted] device=12"
        );
        assert!(!truncated);
        assert_eq!(lines[1].0, Some(named));
        assert_eq!(lines[1].1, format!("outside a span network={named}"));
        assert_eq!(lines[2].0, Some(home));
        assert_eq!(
            lines[2].1,
            "coordinator command dequeued action=\"switch.set\""
        );
        assert_eq!(lines[3].0, Some(home));
        let secrets = ["83FED340", "0x0102", "hunter22"];
        assert!(
            lines
                .iter()
                .all(|(_, text, _)| secrets.iter().all(|s| !text.contains(s)))
        );
    }
    #[test]
    fn secret_field_names_are_matched_by_part() {
        for name in [
            "network_key",
            "key",
            "link_keys",
            "admin_password",
            "api.token",
            "csrf",
            "install_code",
            "INSTALL_CODE",
        ] {
            assert!(secret(name), "{name}");
        }
        for name in [
            "monkey",
            "keyboard",
            "device",
            "code",
            "network",
            "tokenizer",
            "action",
        ] {
            assert!(!secret(name), "{name}");
        }
    }
    #[test]
    fn grants_follow_the_diagnostics_scope_and_network_restrictions() {
        let policy = |scopes: &[&str], networks: Vec<Uuid>, resources: Vec<Uuid>| {
            crate::permissions::Policy {
                admin: false,
                scopes: scopes.iter().map(|s| s.to_string()).collect(),
                networks,
                resources,
            }
        };
        let home = Uuid::new_v4();
        assert_eq!(
            access(&policy(&["read"], vec![], vec![]))
                .unwrap_err()
                .status,
            403
        );
        assert_eq!(
            access(&policy(&["read", "diagnostics"], vec![], vec![])).unwrap(),
            Access { networks: None }
        );
        assert_eq!(
            access(&policy(&["diagnostics"], vec![home], vec![])).unwrap(),
            Access {
                networks: Some(vec![home])
            }
        );
        assert_eq!(
            access(&policy(&["diagnostics"], vec![], vec![Uuid::new_v4()]))
                .unwrap_err()
                .status,
            403
        );
        let granted = Access {
            networks: Some(vec![home]),
        };
        assert!(granted.allows(Some(home)));
        assert!(!granted.allows(Some(Uuid::new_v4())));
        assert!(!granted.allows(None));
        assert!(ALL.allows(None));
    }
}
