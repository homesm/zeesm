//! Recent daemon log lines over HTTP (`GET /api/v1/logs`) and the WebSocket (`logs.follow`).
//! Reads copy one bounded page from the shared ring outside the application actor; the actor
//! only answers which lines the principal may see.
use super::*;
use crate::logging::ring::{self, Access, Line, Query as LogRead};

/// Lines per page or notification, and their estimated JSON bytes.
const PAGE_LINES: usize = 250;
const FOLLOW_LINES: usize = 128;
const PAGE_BYTES: usize = 240 * 1024;
/// A follower reads the ring at most this often, so a burst of lines costs one access check
/// and one message per interval.
const FOLLOW_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LogQuery {
    after: Option<String>,
    epoch: Option<Uuid>,
    level: Option<String>,
    network: Option<Uuid>,
    limit: Option<usize>,
    format: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FollowParams {
    after: Option<String>,
    epoch: Option<Uuid>,
    level: Option<String>,
    network: Option<Uuid>,
}

async fn access(state: &ApiState, principal: &str) -> ApiResult<Access> {
    let value = state.app.call(principal, Action::LogAccess).await?;
    serde_json::from_value(value).map_err(|_| ApiError::unavailable())
}
fn level(value: Option<&str>) -> ApiResult<tracing::Level> {
    Ok(match value.unwrap_or("trace") {
        "error" => tracing::Level::ERROR,
        "warn" => tracing::Level::WARN,
        "info" => tracing::Level::INFO,
        "debug" => tracing::Level::DEBUG,
        "trace" => tracing::Level::TRACE,
        _ => {
            return Err(ApiError::invalid(
                "level must be error, warn, info, debug or trace",
            ));
        }
    })
}
fn sequence(value: Option<&str>) -> ApiResult<Option<u64>> {
    value
        .map(|v| v.parse::<u64>())
        .transpose()
        .map_err(|_| ApiError::invalid("after must be a decimal log sequence"))
}
/// A network filter must lie inside the principal's grants.
fn network(access: &Access, network: Option<Uuid>) -> ApiResult<Option<Uuid>> {
    if network.is_some_and(|n| !access.allows(Some(n))) {
        return Err(ApiError::new(
            403,
            "permission_denied",
            "network outside grants",
        ));
    }
    Ok(network)
}
fn level_name(level: tracing::Level) -> &'static str {
    match level {
        tracing::Level::ERROR => "error",
        tracing::Level::WARN => "warn",
        tracing::Level::INFO => "info",
        tracing::Level::DEBUG => "debug",
        _ => "trace",
    }
}
fn time(line: &Line) -> String {
    line.at.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
fn item(line: &Line) -> Value {
    json!({
        "seq": line.seq.to_string(),
        "at": time(line),
        "level": level_name(line.level),
        "target": line.target,
        "network": line.network,
        "message": line.message,
        "truncated": line.truncated,
    })
}
/// Verbose events the filtered network dropped since start; null without a network filter.
fn network_dropped(network: Option<Uuid>) -> Value {
    network.map_or(Value::Null, |n| {
        json!(crate::logging::network_dropped(n).0.to_string())
    })
}
fn page_value(page: &ring::Page, network: Option<Uuid>) -> Value {
    json!({
        "epoch": page.epoch,
        "items": page.lines.iter().map(item).collect::<Vec<_>>(),
        "next_after": page.next_after.to_string(),
        "oldest_seq": page.oldest.to_string(),
        "newest_seq": page.newest.to_string(),
        "gap": page.gap,
        "more": page.more,
        "dropped": crate::logging::dropped().to_string(),
        "network_dropped": network_dropped(network),
    })
}

pub(super) async fn logs(
    Extension(s): Extension<ApiState>,
    Extension(p): Extension<Principal>,
    Query(q): Query<LogQuery>,
) -> ApiResult<Response> {
    let access = access(&s, &p.0).await?;
    let mut read = LogRead {
        after: sequence(q.after.as_deref())?,
        epoch: q.epoch,
        level: level(q.level.as_deref())?,
        network: network(&access, q.network)?,
        limit: PAGE_LINES,
        bytes: PAGE_BYTES,
    };
    match q.format.as_deref() {
        None | Some("json") => {
            let limit = q.limit.unwrap_or(100);
            if !(1..=PAGE_LINES).contains(&limit) {
                return Err(ApiError::invalid("limit must be between 1 and 250"));
            }
            read.limit = limit;
            Ok(Json(page_value(&ring::read(&access, &read), read.network)).into_response())
        }
        Some("text") => {
            if q.limit.is_some() {
                return Err(ApiError::invalid(
                    "limit applies to JSON pages; a text download holds every retained line",
                ));
            }
            // Every retained matching line: the ring bounds the copy to its own size.
            read.limit = ring::LINES;
            read.bytes = usize::MAX;
            let page = ring::read(&access, &read);
            let mut text = String::with_capacity(
                page.lines
                    .iter()
                    .map(|l| l.message.len() + l.target.len() + 96)
                    .sum(),
            );
            for line in &page.lines {
                text.push_str(&time(line));
                text.push(' ');
                text.push_str(&level_name(line.level).to_uppercase());
                text.push(' ');
                text.push_str(line.target);
                if let Some(network) = line.network {
                    text.push_str(" network=");
                    text.push_str(&network.to_string());
                }
                text.push_str(": ");
                text.push_str(&line.message);
                if line.truncated {
                    text.push_str(" [truncated]");
                }
                text.push('\n');
            }
            let name = format!(
                "attachment; filename=\"zeesm-log-{}.txt\"",
                chrono::Utc::now().format("%Y%m%dT%H%M%SZ")
            );
            Ok((
                [
                    (
                        axum::http::header::CONTENT_TYPE,
                        "text/plain; charset=utf-8".to_owned(),
                    ),
                    (axum::http::header::CONTENT_DISPOSITION, name),
                    (axum::http::header::CACHE_CONTROL, "no-store".to_owned()),
                ],
                text,
            )
                .into_response())
        }
        Some(_) => Err(ApiError::invalid("format must be json or text")),
    }
}

/// One connection's log follower: a cursor and filters, nothing buffered.
pub(super) struct Follow {
    pub(super) id: Uuid,
    after: u64,
    epoch: Uuid,
    level: tracing::Level,
    network: Option<Uuid>,
    updates: tokio::sync::watch::Receiver<u64>,
    pending: bool,
    next: tokio::time::Instant,
}
/// How a delivery ended.
pub(super) enum Delivery {
    Continue,
    /// The principal lost access; the follower ended with a `logs.closed` notice.
    Closed,
    /// The socket failed.
    Failed,
}
impl Follow {
    /// Validate the request and start after `after`, or at the newest line without it.
    pub(super) async fn start(
        state: &ApiState,
        principal: &str,
        params: &Value,
    ) -> ApiResult<(Self, Value)> {
        let params: FollowParams = serde_json::from_value(params.clone())
            .map_err(|_| ApiError::invalid("logs.follow takes after, epoch, level and network"))?;
        let access = access(state, principal).await?;
        let level = level(params.level.as_deref())?;
        let network = network(&access, params.network)?;
        let after = sequence(params.after.as_deref())?;
        // Subscribe before reading the position, so no line falls between them.
        let updates = ring::subscribe();
        let (epoch, newest) = ring::position();
        let follow = Self {
            id: Uuid::new_v4(),
            after: after.unwrap_or(newest),
            epoch: params.epoch.unwrap_or(epoch),
            level,
            network,
            updates,
            pending: after.is_some(),
            next: tokio::time::Instant::now(),
        };
        let result =
            json!({"subscription_id":follow.id,"epoch":epoch,"after":follow.after.to_string()});
        Ok((follow, result))
    }
    /// Wait until new lines exist and the follow interval has passed. Cancel-safe: a wake seen
    /// before cancellation stays pending.
    async fn ready(&mut self) {
        if !self.pending {
            if self.updates.changed().await.is_err() {
                return std::future::pending().await;
            }
            self.pending = true;
        }
        tokio::time::sleep_until(self.next).await;
    }
    /// Send every new visible line in bounded notifications.
    pub(super) async fn deliver(
        &mut self,
        state: &ApiState,
        principal: &str,
        socket: &mut WebSocket,
    ) -> Delivery {
        self.pending = false;
        self.next = tokio::time::Instant::now() + FOLLOW_INTERVAL;
        let checked = access(state, principal)
            .await
            .and_then(|access| network(&access, self.network).map(|_| access));
        let access = match checked {
            Ok(access) => access,
            Err(error) => {
                let closed = json!({"jsonrpc":"2.0","method":"logs.closed","params":{"subscription_id":self.id,"error":error}});
                return if send(socket, closed).await {
                    Delivery::Closed
                } else {
                    Delivery::Failed
                };
            }
        };
        loop {
            let page = ring::read(
                &access,
                &LogRead {
                    after: Some(self.after),
                    epoch: Some(self.epoch),
                    level: self.level,
                    network: self.network,
                    limit: FOLLOW_LINES,
                    bytes: PAGE_BYTES,
                },
            );
            self.after = page.next_after;
            self.epoch = page.epoch;
            if (!page.lines.is_empty() || page.gap)
                && !send(
                    socket,
                    json!({"jsonrpc":"2.0","method":"logs.lines","params":{
                        "subscription_id":self.id,"epoch":page.epoch,
                        "items":page.lines.iter().map(item).collect::<Vec<_>>(),
                        "gap":page.gap,"dropped":crate::logging::dropped().to_string(),
                        "network_dropped":network_dropped(self.network)}}),
                )
                .await
            {
                return Delivery::Failed;
            }
            if !page.more {
                return Delivery::Continue;
            }
        }
    }
}
/// The next delivery of a connection's follower; never completes without one.
pub(super) async fn wait(follow: &mut Option<Follow>) {
    match follow {
        Some(follow) => follow.ready().await,
        None => std::future::pending().await,
    }
}
