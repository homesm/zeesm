//! Optional stateless Streamable HTTP using the official SDK and shared API admission.
#[path = "mcp_oauth.rs"]
mod oauth;
use super::{Gateway, local::Local};
use crate::{
    api::ApiState,
    app::Action,
    config::{Api, Mcp},
    model::ApiError,
};
use axum::{
    Json, Router,
    extract::{Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{any, get},
};
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
};
use serde_json::json;
use std::{collections::BTreeSet, sync::Arc, time::Duration};
use tower::ServiceExt;

fn url(value: &str) -> anyhow::Result<reqwest::Url> {
    anyhow::ensure!(value.len() <= 2048, "MCP URL exceeds bound");
    anyhow::ensure!(
        !value.chars().any(char::is_control),
        "MCP URL contains control characters"
    );
    let parsed = reqwest::Url::parse(value)?;
    let local = parsed.host_str().is_some_and(|s| {
        s.trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
    });
    anyhow::ensure!(
        parsed.scheme() == "https" || parsed.scheme() == "http" && local,
        "MCP URLs require HTTPS or literal loopback HTTP"
    );
    anyhow::ensure!(
        parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.query().is_none()
            && parsed.fragment().is_none(),
        "MCP URL cannot contain credentials, query or fragment"
    );
    Ok(parsed)
}
pub fn validate(config: &Mcp, api: &Api) -> anyhow::Result<()> {
    let resource = url(&config.resource)?;
    anyhow::ensure!(resource.path() == "/mcp", "MCP resource must end in /mcp");
    anyhow::ensure!(
        resource.as_str() == config.resource,
        "MCP resource must be a canonical URL"
    );
    url(&config.issuer)?;
    let jwks = url(&config.jwks_url)?;
    if let Some(path) = &config.jwks_ca_file {
        anyhow::ensure!(
            path.is_absolute(),
            "MCP JWKS certificate authority file must use an absolute path"
        );
        anyhow::ensure!(
            jwks.scheme() == "https",
            "an MCP JWKS certificate authority requires an HTTPS JWKS URL"
        );
    }
    anyhow::ensure!(
        !config.principals.is_empty() && config.principals.len() + api.credentials.len() <= 64,
        "MCP requires configured subjects within the shared 64-principal bound"
    );
    let mut subjects = BTreeSet::new();
    for principal in &config.principals {
        anyhow::ensure!(
            !principal.subject.is_empty()
                && principal.subject.len() <= 256
                && !principal.subject.chars().any(char::is_control)
                && subjects.insert(&principal.subject),
            "invalid or duplicate MCP subject"
        );
        crate::credentials::validate_grants(
            &principal.scopes,
            &principal.networks,
            &principal.resources,
            None,
        )?;
        anyhow::ensure!(
            principal.scopes.iter().any(|s| s == "read"),
            "MCP grants require read"
        );
    }
    Ok(())
}
struct Shared {
    api: ApiState,
    config: Arc<Mcp>,
    fingerprint: [u8; 32],
    verifier: oauth::Verifier,
    host: String,
    origin: String,
    metadata_url: String,
    tools: Arc<rmcp::handler::server::router::tool::ToolRouter<Gateway>>,
}
struct Output {
    bytes: axum::body::Bytes,
    _permit: tokio::sync::OwnedSemaphorePermit,
    _deadline: Option<crate::server::TransferGuard>,
}
impl AsRef<[u8]> for Output {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}
/// Read the configured JWKS certificate authorities before activation, so a missing or
/// invalid file refuses the configuration instead of failing after it is committed.
pub fn authorities(config: &Mcp) -> anyhow::Result<Option<Vec<reqwest::Certificate>>> {
    let Some(path) = &config.jwks_ca_file else {
        return Ok(None);
    };
    let pem = crate::transport::bounded_pem(path, false)?;
    let roots = reqwest::Certificate::from_pem_bundle(&pem)?;
    anyhow::ensure!(
        !roots.is_empty() && roots.len() <= 16,
        "MCP JWKS certificate authority file must hold 1 to 16 certificates"
    );
    Ok(Some(roots))
}
pub fn router(
    api: ApiState,
    config: &Mcp,
    authorities: Option<Vec<reqwest::Certificate>>,
) -> anyhow::Result<Router<ApiState>> {
    let resource = url(&config.resource)?;
    let host = format!(
        "{}{}",
        resource.host_str().unwrap(),
        resource.port().map(|p| format!(":{p}")).unwrap_or_default()
    );
    let origin = resource.origin().ascii_serialization();
    let config = Arc::new(config.clone());
    let shared = Arc::new(Shared {
        api,
        verifier: oauth::Verifier::new(config.clone(), authorities)?,
        fingerprint: config.fingerprint(),
        config,
        host,
        metadata_url: format!("{origin}/.well-known/oauth-protected-resource/mcp"),
        origin,
        tools: Arc::new(Gateway::tool_router()),
    });
    Ok(Router::new()
        .route("/mcp", any(handle))
        .route("/.well-known/oauth-protected-resource/mcp", get(metadata))
        .with_state(shared))
}
fn overloaded() -> Response {
    ApiError::new(
        429,
        "resource_limit",
        "MCP request budget exhausted; retry later",
    )
    .into_response()
}
fn denied(shared: &Shared, error: oauth::Error) -> Response {
    if matches!(error, oauth::Error::Rate) {
        return overloaded();
    }
    let (status, code) = match error {
        oauth::Error::Missing => (401, "unauthenticated"),
        oauth::Error::Invalid => (401, "invalid_token"),
        oauth::Error::Scope => (403, "insufficient_scope"),
        oauth::Error::Unavailable => (503, "authorization_unavailable"),
        oauth::Error::Rate => unreachable!(),
    };
    let mut response = ApiError::new(
        status,
        code,
        "MCP authorization unavailable or insufficient",
    )
    .into_response();
    if status != 503 {
        let detail = if matches!(error, oauth::Error::Missing) {
            String::new()
        } else {
            format!(", error=\"{code}\"")
        };
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            format!(
                "Bearer resource_metadata=\"{}\"{detail}, scope=\"read\"",
                shared.metadata_url
            )
            .parse()
            .unwrap(),
        );
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
}
async fn metadata(State(shared): State<Arc<Shared>>) -> Response {
    let Ok(_permit) = shared.api.requests.clone().try_acquire_owned() else {
        return overloaded();
    };
    if !shared.api.limits.lock().unwrap().session_probe() {
        return overloaded();
    }
    let scopes: BTreeSet<_> = shared
        .config
        .principals
        .iter()
        .flat_map(|p| p.scopes.iter())
        .collect();
    ([(header::CACHE_CONTROL,"no-store")],Json(json!({"resource":shared.config.resource,"authorization_servers":[shared.config.issuer],"scopes_supported":scopes,"bearer_methods_supported":["header"],"resource_name":"zeesm MCP"}))).into_response()
}
async fn handle(State(shared): State<Arc<Shared>>, request: Request) -> Response {
    let Ok(_permit) = shared.api.requests.clone().try_acquire_owned() else {
        return overloaded();
    };
    let headers = request.headers();
    if headers.get(header::HOST).and_then(|v| v.to_str().ok()) != Some(shared.host.as_str())
        || headers
            .get(header::ORIGIN)
            .is_some_and(|v| v.to_str().ok() != Some(shared.origin.as_str()))
    {
        return ApiError::new(403, "origin_denied", "MCP host or origin denied").into_response();
    }
    let source = request
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|v| v.0.ip())
        .unwrap_or(std::net::IpAddr::from([127, 0, 0, 1]));
    let token = if headers.get_all(header::AUTHORIZATION).iter().count() == 1 {
        headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
    } else {
        None
    };
    let identity = match token {
        Some(token) => shared.verifier.authenticate(token).await,
        None => Err(oauth::Error::Missing),
    };
    let identity = match identity {
        Ok(identity) => identity,
        Err(error) => {
            if !matches!(error, oauth::Error::Unavailable | oauth::Error::Rate)
                && !shared.api.limits.lock().unwrap().failure(source)
            {
                return overloaded();
            }
            return denied(&shared, error);
        }
    };
    if !shared
        .api
        .limits
        .lock()
        .unwrap()
        .request(&identity.principal)
    {
        return overloaded();
    }
    let app = shared.api.app.clone().with_oauth(
        identity.principal.clone(),
        shared.fingerprint,
        identity.expires,
        identity.scopes,
    );
    if app
        .call(&identity.principal, Action::Authorize)
        .await
        .is_err()
    {
        return denied(&shared, oauth::Error::Invalid);
    }
    let Ok(mut bytes_permit) = shared
        .api
        .app
        .outbound_bytes
        .clone()
        .try_acquire_many_owned(1024 * 1024)
    else {
        return overloaded();
    };
    let deadlines = request
        .extensions()
        .get::<crate::server::TransferDeadlines>()
        .cloned();
    let (parts, body) = request.into_parts();
    let bytes = match tokio::time::timeout(
        Duration::from_secs(10),
        axum::body::to_bytes(body, 256 * 1024),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => {
            return ApiError::new(
                413,
                "invalid_request",
                "MCP body exceeds 256 KiB or is incomplete",
            )
            .into_response();
        }
        Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
    };
    if !crate::json_input::allowed(&bytes) {
        return ApiError::new(400, "invalid_request", "MCP JSON nesting exceeds 32")
            .into_response();
    }
    let gateway = Gateway::local(
        Local {
            app,
            principal: identity.principal,
        },
        shared.tools.clone(),
    );
    let configuration = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_sse_keep_alive(None)
        .with_sse_retry(None)
        .with_max_request_body_bytes(256 * 1024)
        .with_allowed_hosts([shared.host.clone()])
        .with_allowed_origins([shared.origin.clone()]);
    let service = StreamableHttpService::new(
        move || Ok(gateway.clone()),
        Arc::new(LocalSessionManager::default()),
        configuration,
    );
    let request = Request::from_parts(parts, axum::body::Body::from(bytes));
    let response = match service.oneshot(request).await {
        Ok(response) => response,
        Err(never) => match never {},
    };
    let (mut parts, body) = response.into_parts();
    // Tools return ordinary operation receipts; no long-lived HTTP stream is needed.
    let bytes = match tokio::time::timeout(
        Duration::from_secs(15),
        axum::body::to_bytes(axum::body::Body::new(body), super::HTTP_BYTES),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        _ => {
            return ApiError::new(
                503,
                "resource_limit",
                "MCP response exceeded its byte or time budget",
            )
            .into_response();
        }
    };
    parts
        .headers
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    let retained = bytes_permit.split(bytes.len().max(1)).unwrap();
    drop(bytes_permit);
    let bytes = axum::body::Bytes::from_owner(Output {
        bytes,
        _permit: retained,
        // The owner survives Hyper's body polling and every transport clone.
        // A stalled socket must not retain response ownership indefinitely.
        _deadline: deadlines.map(|deadlines| {
            deadlines.arm(
                uuid::Uuid::new_v4(),
                tokio::time::Instant::now() + Duration::from_secs(5),
            )
        }),
    });
    Response::from_parts(parts, axum::body::Body::from(bytes))
}
