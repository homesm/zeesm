//! Shared MCP tools over stdio and optional HTTP, using authorized application contracts.
#[path = "mcp_http.rs"]
pub mod http;
#[path = "mcp_local.rs"]
mod local;
#[path = "mcp_transport.rs"]
mod transport;
use crate::model::ApiError;
use rmcp::{
    Json, ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, tool::IntoCallToolResult, wrapper::Parameters},
    model::{CallToolResponse, CallToolResult, JsonObject, ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{path::Path, sync::Arc, time::Duration};
use uuid::Uuid;

/// Structured application results are limited to 256 KiB, as over the API.
const RESULT_BYTES: usize = 256 * 1024;
/// Room for the JSON-RPC envelope around a tool result.
const ENVELOPE_BYTES: usize = 1024;
/// The stdio transport's message budget and the HTTP connector's response budget.
const STDIO_BYTES: usize = 256 * 1024;
pub(crate) const HTTP_BYTES: usize = 512 * 1024;

/// A tool error: the shared API error object (`code`, `message`, `request_id`) under `error`
/// and the HTTP status the API answers it with, so MCP clients see the API's refusals.
#[derive(Debug)]
pub struct Failure {
    status: u16,
    error: Value,
}
impl From<ApiError> for Failure {
    fn from(error: ApiError) -> Self {
        Self {
            status: error.status,
            error: json!({"code":error.code,"message":error.message,"request_id":error.request_id}),
        }
    }
}
impl Failure {
    fn invalid(message: &str) -> Self {
        ApiError::invalid(message).into()
    }
    fn too_large() -> Self {
        ApiError::new(
            413,
            "resource_limit",
            "Result exceeds the MCP response budget; request a smaller page or a single device.",
        )
        .into()
    }
}
impl IntoCallToolResult for Failure {
    fn into_call_tool_result(self) -> Result<CallToolResponse, rmcp::ErrorData> {
        // Clients that read only text get the API's plain message.
        let message = self.error["message"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let mut result =
            CallToolResult::structured_error(json!({"status":self.status,"error":self.error}));
        result.content = vec![rmcp::model::ContentBlock::text(message)];
        Ok(result.into())
    }
}
type Reply = Result<Json<Value>, Failure>;
/// Counts a result's compact JSON and the escapes its text copy adds, without encoding it.
struct Encoded {
    bytes: usize,
    escapes: usize,
    limit: usize,
}
impl std::io::Write for Encoded {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.bytes += bytes.len();
        self.escapes += bytes.iter().filter(|b| matches!(b, b'"' | b'\\')).count();
        if self.bytes > self.limit {
            return Err(std::io::Error::other("MCP result limit"));
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
/// A value's compact JSON bytes and the escapes its text copy adds, within the result limit.
fn counted(value: &Value) -> Option<(usize, usize)> {
    let mut size = Encoded {
        bytes: 0,
        escapes: 0,
        limit: RESULT_BYTES,
    };
    serde_json::to_writer(&mut size, value).ok()?;
    Some((size.bytes, size.escapes))
}
/// The bytes a tool result occupies on the wire: the SDK sends the structured value and,
/// for clients that read only text, the same JSON as an escaped string.
fn wire(bytes: usize, escapes: usize) -> usize {
    2 * bytes + escapes + 2
}
fn encoded(value: &Value) -> Option<usize> {
    counted(value).map(|(bytes, escapes)| wire(bytes, escapes))
}
/// The `execute` input: the shared operation envelope. Each action's arguments, target kinds,
/// permission, revision requirement and dangerous flag come from `available_actions`.
fn execute_input() -> Arc<JsonObject> {
    let schema = json!({
        "type":"object",
        "properties":{"request":crate::schema::operation_envelope()},
        "required":["request"],
        "additionalProperties":false,
    });
    match schema {
        Value::Object(object) => Arc::new(object),
        _ => unreachable!("the execute input schema is an object"),
    }
}

#[derive(Clone)]
pub struct Gateway {
    client: Option<reqwest::Client>,
    base: reqwest::Url,
    token: Option<String>,
    allow_control: bool,
    tool_router: Arc<ToolRouter<Self>>,
    local: Option<Arc<local::Local>>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Page {
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ActionTarget {
    target_kind: String,
    target_id: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NetworkMap {
    pub network_id: String,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NetworkSettings {
    pub network_id: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Batteries {
    #[serde(default)]
    pub network_id: Option<String>,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Device {
    resource_id: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OperationId {
    operation_id: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Execute {
    request: Value,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Cancel {
    operation_id: String,
    request_id: String,
    admit_before: String,
}
impl Gateway {
    fn new(
        base: &str,
        token: Option<String>,
        unix_socket: Option<&Path>,
        allow_control: bool,
    ) -> anyhow::Result<Self> {
        if unix_socket.is_some() && token.is_some() {
            anyhow::bail!(
                "Unix-socket authentication uses the daemon's peer UID mapping, not a bearer credential"
            );
        }
        if unix_socket.is_none() && token.is_none() {
            anyhow::bail!("HTTP API access requires a credential");
        }
        let base = if unix_socket.is_some() {
            "http://localhost"
        } else {
            base
        };
        let base = reqwest::Url::parse(base)?;
        if !base.username().is_empty()
            || base.password().is_some()
            || base.query().is_some()
            || base.fragment().is_some()
            || base.path() != "/"
        {
            anyhow::bail!("API URL must be an origin without credentials, query or fragment");
        }
        if base.scheme() != "https"
            && !(base.scheme() == "http"
                && base
                    .host_str()
                    .is_some_and(|s| ["127.0.0.1", "localhost", "[::1]", "::1"].contains(&s)))
        {
            anyhow::bail!("remote MCP API access requires HTTPS");
        }
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none());
        if let Some(path) = unix_socket {
            if !path.is_absolute() {
                anyhow::bail!("MCP Unix socket must use an absolute path");
            }
            #[cfg(unix)]
            {
                client = client.no_proxy().unix_socket(path.to_path_buf());
            }
            #[cfg(not(unix))]
            {
                anyhow::bail!("MCP Unix socket requires a Unix host");
            }
        }
        Ok(Self {
            client: Some(client.build()?),
            base,
            token,
            allow_control,
            tool_router: Arc::new(Self::tool_router()),
            local: None,
        })
    }
    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, Failure> {
        if let Some(local) = &self.local {
            return local.request(method, path, body).await;
        }
        let unavailable = |message: &str| Failure::from(ApiError::new(503, "unavailable", message));
        let url = self
            .base
            .join(&format!("api/v1/{path}"))
            .map_err(|_| Failure::invalid("invalid API path"))?;
        let mut request = self
            .client
            .as_ref()
            .ok_or_else(|| unavailable("MCP transport unavailable"))?
            .request(method, url);
        if let Some(token) = &self.token {
            request = request.bearer_auth(token);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let mut response = request
            .send()
            .await
            .map_err(|_| unavailable("daemon unavailable"))?;
        let status = response.status();
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| unavailable("incomplete daemon response"))?
        {
            if bytes.len() + chunk.len() > RESULT_BYTES {
                return Err(Failure::too_large());
            }
            bytes.extend_from_slice(&chunk);
        }
        let value: Value =
            serde_json::from_slice(&bytes).map_err(|_| unavailable("invalid daemon response"))?;
        if status.is_success() {
            return Ok(value);
        }
        // The daemon's error object passes through unchanged; anything else is not one.
        if value["code"].is_string() && value["message"].is_string() {
            return Err(Failure {
                status: status.as_u16(),
                error: value,
            });
        }
        Err(unavailable("daemon rejected request"))
    }
    async fn page(&self, collection: &str, page: Page) -> Result<Value, Failure> {
        let limit = page.limit.unwrap_or(100);
        if !(1..=250).contains(&limit) {
            return Err(Failure::invalid("limit must be 1..250"));
        }
        let mut url = self
            .base
            .join(&format!("api/v1/{collection}"))
            .map_err(|_| Failure::invalid("invalid collection"))?;
        url.query_pairs_mut()
            .append_pair("limit", &limit.to_string());
        if let Some(cursor) = page.cursor {
            if cursor.len() > 128 {
                return Err(Failure::invalid("invalid cursor"));
            }
            url.query_pairs_mut().append_pair("cursor", &cursor);
        }
        let path = format!("{}?{}", collection, url.query().unwrap_or(""));
        self.request(reqwest::Method::GET, &path, None).await
    }
    fn control(&self) -> Result<(), Failure> {
        if !self.allow_control {
            Err(ApiError::new(
                403,
                "permission_denied",
                "MCP is read-only; control requires explicit provisioning",
            )
            .into())
        } else {
            Ok(())
        }
    }
    /// A result that fits the transport's budget with its text copy, or a `resource_limit`
    /// error the client answers with a smaller page.
    fn reply(&self, value: Value) -> Reply {
        match encoded(&value) {
            Some(bytes) if bytes <= self.budget() => Ok(Json(value)),
            _ => Err(Failure::too_large()),
        }
    }
    fn budget(&self) -> usize {
        if self.local.is_some() {
            HTTP_BYTES - ENVELOPE_BYTES
        } else {
            STDIO_BYTES - ENVELOPE_BYTES
        }
    }
    /// A listing page within the transport's budget. A page that does not fit keeps as many
    /// items as fit and continues after them in the same snapshot; its cursor carries that
    /// count (`~n`) so the following pages are asked for no more. A whole collection that came
    /// as one page is listed again in pages of what fits. Only a last page that still does not
    /// fit answers `resource_limit`, after its snapshot was released.
    async fn listing(&self, collection: &str, page: Page) -> Reply {
        let (cursor, cap) = match page.cursor {
            Some(cursor) => match cursor.rsplit_once('~') {
                Some((inner, cap)) => {
                    let cap = cap
                        .parse::<usize>()
                        .ok()
                        .filter(|cap| (1..=250).contains(cap))
                        .ok_or_else(|| Failure::invalid("invalid cursor"))?;
                    (Some(inner.to_owned()), Some(cap))
                }
                None => (Some(cursor), None),
            },
            None => (None, None),
        };
        let fresh = cursor.is_none();
        let requested = page.limit.unwrap_or(100);
        if !(1..=250).contains(&requested) {
            return Err(Failure::invalid("limit must be 1..250"));
        }
        let limit = cap.map_or(requested, |cap| requested.min(cap));
        let value = self
            .page(
                collection,
                Page {
                    cursor,
                    limit: Some(limit),
                },
            )
            .await?;
        let (value, cap) = match self.fit(value)? {
            Fit::Whole(value) => (value, cap),
            Fit::Cut(value, kept) => (value, Some(kept)),
            Fit::Single(kept) if fresh => {
                let again = Page {
                    cursor: None,
                    limit: Some(kept),
                };
                match self.fit(self.page(collection, again).await?)? {
                    Fit::Whole(value) => (value, Some(kept)),
                    Fit::Cut(value, kept) => (value, Some(kept)),
                    Fit::Single(_) => return Err(Failure::too_large()),
                }
            }
            Fit::Single(_) => return Err(Failure::too_large()),
        };
        let mut value = value;
        if let (Some(cap), Some(next)) = (cap, value["next_cursor"].as_str()) {
            value["next_cursor"] = json!(format!("{next}~{cap}"));
        }
        self.reply(value)
    }
    /// Whether a page fits the budget, how many of its leading items do, and whether it can be
    /// cut there: only a page that continues in its own snapshot can.
    fn fit(&self, mut value: Value) -> Result<Fit, Failure> {
        let budget = self.budget();
        if encoded(&value).is_some_and(|bytes| bytes <= budget) {
            return Ok(Fit::Whole(value));
        }
        let snapshot = value["snapshot_id"].as_str().map(str::to_owned);
        let end = value["next_cursor"]
            .as_str()
            .and_then(|cursor| cursor.rsplit_once(':'))
            .filter(|(id, _)| snapshot.as_deref() == Some(*id))
            .and_then(|(_, end)| end.parse::<usize>().ok());
        let items = match value["items"].as_array_mut() {
            Some(items) => std::mem::take(items),
            None => return Err(Failure::too_large()),
        };
        let (mut bytes, mut escapes) = counted(&value).ok_or_else(Failure::too_large)?;
        let mut kept = 0;
        for item in &items {
            let (item_bytes, item_escapes) = counted(item).ok_or_else(Failure::too_large)?;
            let separator = usize::from(kept > 0);
            if bytes + item_bytes + separator > RESULT_BYTES
                || wire(bytes + item_bytes + separator, escapes + item_escapes) > budget
            {
                break;
            }
            bytes += item_bytes + separator;
            escapes += item_escapes;
            kept += 1;
        }
        if kept == 0 {
            return Err(Failure::too_large());
        }
        let (Some(snapshot), Some(start)) =
            (snapshot, end.and_then(|end| end.checked_sub(items.len())))
        else {
            return Ok(Fit::Single(kept));
        };
        value["next_cursor"] = json!(format!("{snapshot}:{}", start + kept));
        value["items"] = Value::Array(items.into_iter().take(kept).collect());
        Ok(Fit::Cut(value, kept))
    }
}
/// How a listing page fits the transport's budget.
enum Fit {
    Whole(Value),
    /// Cut after this many items, continuing in the same snapshot.
    Cut(Value, usize),
    /// A page without a continuation of which only this many items fit.
    Single(usize),
}
#[tool_router]
impl Gateway {
    #[tool(
        description = "Discover typed actions, permissions, revisions and evidence for an authorized target",
        annotations(read_only_hint = true)
    )]
    async fn available_actions(&self, Parameters(p): Parameters<ActionTarget>) -> Reply {
        if !matches!(
            p.target_kind.as_str(),
            "network" | "resource" | "component" | "group" | "binding" | "scene" | "service"
        ) {
            return Err(Failure::invalid("invalid target kind"));
        }
        let id = if p.target_kind == "service" {
            if p.target_id != "daemon" {
                return Err(Failure::invalid("invalid service target"));
            }
            "daemon".to_owned()
        } else {
            p.target_id
                .parse::<Uuid>()
                .map_err(|_| Failure::invalid("invalid target ID"))?
                .to_string()
        };
        let mut data = self
            .request(
                reqwest::Method::GET,
                &format!("actions?target_kind={}&target_id={}", p.target_kind, id),
                None,
            )
            .await?;
        if !self.allow_control
            && let Some(items) = data["items"].as_array_mut()
        {
            items.retain(|d| d["permission"] == "read" || d["permission"] == "diagnostics");
            for d in items {
                d["available"] = json!(false);
                d["unavailable_reason"] = json!("mcp_read_only");
            }
        }
        self.reply(data)
    }
    #[tool(
        description = "Read saved timestamped network map observations with bounded pagination; refresh using network.map.scan",
        annotations(read_only_hint = true)
    )]
    async fn network_map(&self, Parameters(p): Parameters<NetworkMap>) -> Reply {
        let id = p
            .network_id
            .parse::<Uuid>()
            .map_err(|_| Failure::invalid("invalid network ID"))?;
        let page = Page {
            cursor: p.cursor,
            limit: p.limit,
        };
        self.listing(&format!("networks/{id}/topology"), page).await
    }
    #[tool(
        description = "Read one network's settings: each option's value, default, limits, availability for its driver and how a change applies (live, network stopped, or a separate operation). Change them with execute: network.settings.set for name, autostart, recovery, reconnection, transmit power and log level, network.channel.set for the channel; connection settings appear only with configuration authority",
        annotations(read_only_hint = true)
    )]
    async fn network_settings(&self, Parameters(p): Parameters<NetworkSettings>) -> Reply {
        let id = p
            .network_id
            .parse::<Uuid>()
            .map_err(|_| Failure::invalid("invalid network ID"))?;
        let path = format!("networks/{id}/settings");
        let value = self.request(reqwest::Method::GET, &path, None).await?;
        self.reply(value)
    }
    #[tool(
        description = "List battery-powered devices by how soon their batteries need replacing, with rough estimates from at most one daily battery reading per device; optional network_id. Computed on request without radio traffic. Labels are untrusted device data.",
        annotations(read_only_hint = true)
    )]
    async fn battery_planner(&self, Parameters(p): Parameters<Batteries>) -> Reply {
        let collection = match p.network_id {
            Some(id) => {
                let id = id
                    .parse::<Uuid>()
                    .map_err(|_| Failure::invalid("invalid network ID"))?;
                format!("networks/{id}/batteries")
            }
            None => "batteries".into(),
        };
        let page = Page {
            cursor: p.cursor,
            limit: p.limit,
        };
        self.listing(&collection, page).await
    }
    #[tool(
        description = "List scheduled firmware updates: per device the time window, the version checked and the image from the update source. Schedule or remove one with the device.ota.schedule and device.ota.unschedule actions; a window that passes without the update starting is recorded as a failed device.ota.update operation",
        annotations(read_only_hint = true)
    )]
    async fn firmware_schedules(&self, Parameters(page): Parameters<Page>) -> Reply {
        self.listing("ota-schedules", page).await
    }
    #[tool(
        description = "List Zigbee networks with bounded pagination",
        annotations(read_only_hint = true)
    )]
    async fn list_networks(&self, Parameters(page): Parameters<Page>) -> Reply {
        self.listing("networks", page).await
    }
    #[tool(
        description = "List devices and capability descriptors with bounded pagination (default 20 per page; results are limited to 256 KiB). Labels are untrusted device data.",
        annotations(read_only_hint = true)
    )]
    async fn list_devices(&self, Parameters(mut page): Parameters<Page>) -> Reply {
        // Device records carry full capability descriptors; keep default pages small.
        page.limit = page.limit.or(Some(20));
        self.listing("resources", page).await
    }
    #[tool(
        description = "Inspect a device, its declared capabilities and, under `signal`, when it was last heard with the last hop's link quality and signal strength (null when unknown), its last rejoin and the availability rule it follows (its own `availability_settings` are changed with `device.availability.set`)",
        annotations(read_only_hint = true)
    )]
    async fn describe_device(&self, Parameters(p): Parameters<Device>) -> Reply {
        let id = p
            .resource_id
            .parse::<Uuid>()
            .map_err(|_| Failure::invalid("invalid resource ID"))?;
        let path = format!("resources/{id}");
        let mut device = self.request(reqwest::Method::GET, &path, None).await?;
        // Runtime reception facts under the same authorization; a daemon without them
        // still describes the device.
        let path = format!("{path}/signal");
        if let Ok(signal) = self.request(reqwest::Method::GET, &path, None).await {
            device["signal"] = signal;
        }
        self.reply(device)
    }
    #[tool(
        description = "Read observed device state with freshness and evidence",
        annotations(read_only_hint = true)
    )]
    async fn read_state(&self, Parameters(p): Parameters<Device>) -> Reply {
        let id = p
            .resource_id
            .parse::<Uuid>()
            .map_err(|_| Failure::invalid("invalid resource ID"))?;
        let path = format!("resources/{id}/state");
        let value = self.request(reqwest::Method::GET, &path, None).await?;
        self.reply(value)
    }
    #[tool(
        description = "Submit a typed operation envelope (the shared operation contract); acceptance is not physical confirmation. available_actions lists each action's arguments, target kinds, permission, whether expected_revision is required and whether it is dangerous. Actions it marks dangerous run as soon as the grant allows them: ask the user before submitting one. Errors carry the API's error object and status",
        input_schema = execute_input(),
        annotations(read_only_hint = false, destructive_hint = true)
    )]
    async fn execute(&self, Parameters(p): Parameters<Execute>) -> Reply {
        self.control()?;
        let request: crate::model::OperationRequest = serde_json::from_value(p.request)
            .map_err(|_| Failure::invalid("invalid operation envelope"))?;
        let value = self
            .request(reqwest::Method::POST, "operations", Some(json!(request)))
            .await?;
        self.reply(value)
    }
    #[tool(
        description = "Read the status and outcome evidence of an operation",
        annotations(read_only_hint = true)
    )]
    async fn operation_status(&self, Parameters(p): Parameters<OperationId>) -> Reply {
        let id = p
            .operation_id
            .parse::<Uuid>()
            .map_err(|_| Failure::invalid("invalid operation ID"))?;
        let path = format!("operations/{id}");
        let value = self.request(reqwest::Method::GET, &path, None).await?;
        self.reply(value)
    }
    #[tool(
        description = "Request cancellation of untransmitted work; already transmitted effects cannot be undone",
        annotations(read_only_hint = false, destructive_hint = false)
    )]
    async fn cancel_operation(&self, Parameters(p): Parameters<Cancel>) -> Reply {
        self.control()?;
        let id = p
            .operation_id
            .parse::<Uuid>()
            .map_err(|_| Failure::invalid("invalid operation ID"))?;
        let request: crate::model::CancellationRequest = serde_json::from_value(
            json!({"request_id":p.request_id,"admit_before":p.admit_before}),
        )
        .map_err(|_| Failure::invalid("invalid cancellation envelope"))?;
        let path = format!("operations/{id}/cancel");
        let value = self
            .request(reqwest::Method::POST, &path, Some(json!(request)))
            .await?;
        self.reply(value)
    }
    #[tool(
        description = "Inspect gateway and network health without running a radio scan. Each network carries its `checkup`: plain-advice findings with a stable code, a severity (attention, tip or good), counts and the affected devices, computed from data the gateway already holds; and its `traffic`: message rates, repeated reports, delivery failures by cause and findings, counted only while the network's traffic_statistics setting is on (`enabled` says whether it is)",
        annotations(read_only_hint = true)
    )]
    async fn diagnostics(&self) -> Reply {
        let mut health = self.request(reqwest::Method::GET, "health", None).await?;
        // The same checkup the API and UI show, under the same grants; a network that
        // cannot be checked keeps its health entry without one.
        if let Some(networks) = health["networks"].as_array_mut() {
            for network in networks {
                let id: Option<Uuid> = network["id"].as_str().and_then(|id| id.parse().ok());
                let Some(path) = id.map(|id| format!("networks/{id}/checkup")) else {
                    continue;
                };
                let checkup = self.request(reqwest::Method::GET, &path, None).await;
                if let Ok(checkup) = checkup {
                    network["checkup"] = checkup;
                }
                let path = format!("{}/traffic", path.trim_end_matches("/checkup"));
                if let Ok(traffic) = self.request(reqwest::Method::GET, &path, None).await {
                    network["traffic"] = traffic;
                }
            }
        }
        self.reply(health)
    }
    #[tool(
        description = "Runtime summary: build and version, memory, CPU, storage, networks, coordinators and device counts. Computed on request.",
        annotations(read_only_hint = true)
    )]
    async fn runtime_summary(&self) -> Reply {
        let value = self.request(reqwest::Method::GET, "runtime", None).await?;
        self.reply(value)
    }
}
#[tool_handler(router=self.tool_router)]
impl ServerHandler for Gateway {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_server_info(
            rmcp::model::Implementation::new("zeesm", env!("CARGO_PKG_VERSION")),
        )
    }
}
pub async fn stdio(
    base: &str,
    token_file: Option<&Path>,
    unix_socket: Option<&Path>,
    allow_control: bool,
) -> anyhow::Result<()> {
    let token = if let Some(token_file) = token_file {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if std::fs::metadata(token_file)?.permissions().mode() & 0o077 != 0 {
                anyhow::bail!("token file must be private (0600)");
            }
        }
        Some(crate::permissions::read_token(token_file)?)
    } else {
        None
    };
    let gateway = Gateway::new(base, token, unix_socket, allow_control)?;
    let (input, output) = rmcp::transport::stdio();
    let (transport, fault) = transport::Bounded::new(input, output);
    let server = gateway.serve(transport).await?;
    server.waiting().await?;
    if let Some(reason) = *fault.borrow() {
        anyhow::bail!("{reason}");
    }
    Ok(())
}
