use crate::{
    app::{Action, App},
    config::Config,
    model::*,
};
use axum::{
    Extension, Json, Router,
    extract::{
        DefaultBodyLimit, Path, Query, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;
use uuid::Uuid;
#[path = "api_artifacts.rs"]
mod artifacts;
#[path = "api_configuration.rs"]
mod configuration_validation;
#[path = "api_logs.rs"]
mod logs;
#[path = "api_representation.rs"]
mod representation;
#[path = "api_sign_in.rs"]
mod sign_in;
#[path = "api_support.rs"]
mod support;
#[cfg(feature = "self-update")]
#[path = "api_update.rs"]
mod update;

struct Session {
    principal: String,
    generation: Option<crate::credentials::Authority>,
    csrf_hash: [u8; 32],
    csrf: String,
    created: Instant,
    last_used: Instant,
}
#[derive(Clone)]
pub struct ApiState {
    pub app: App,
    streams: Arc<Semaphore>,
    pub(crate) requests: Arc<Semaphore>,
    sessions: Arc<Mutex<BTreeMap<[u8; 32], Session>>>,
    pub(crate) limits: Arc<Mutex<crate::limits::Limits>>,
    unix_peers: Arc<BTreeMap<String, String>>,
    administrator_uid: u32,
    languages: Arc<crate::ui_languages::Store>,
    /// One password derivation at a time bounds sign-in CPU.
    password_work: Arc<Semaphore>,
    /// The gateway serves plain HTTP on a local network (`[api] plain_http`).
    plain_http: bool,
    /// The gateway's own updates; none where something else installs zeesm.
    #[cfg(feature = "self-update")]
    updates: Option<Arc<crate::update::Updates>>,
}
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PageQuery {
    limit: Option<usize>,
    cursor: Option<String>,
}
pub fn router(app: App, config: &Config, ui: PreparedUi) -> anyhow::Result<Router> {
    router_with_state(ApiState::new(app, config), config, ui)
}
impl ApiState {
    pub fn new(app: App, config: &Config) -> Self {
        // Stream and request slots grow with the networks running (see `sizing`).
        let sizing = app.sizing();
        Self {
            streams: sizing.streams.semaphore(),
            requests: sizing.requests.semaphore(),
            app,
            sessions: Arc::new(Mutex::new(BTreeMap::new())),
            limits: Arc::new(Mutex::new(crate::limits::Limits::default())),
            unix_peers: Arc::new(config.api.unix_peers.clone()),
            administrator_uid: config.api.administrator_uid,
            password_work: Arc::new(Semaphore::new(1)),
            plain_http: config.api.plain_http,
            // The URL was validated with the configuration; an invalid one disables installs.
            languages: Arc::new(
                crate::ui_languages::Store::new(
                    &config.data_dir,
                    config.ui.language_packs_url.as_deref(),
                )
                .or_else(|_| crate::ui_languages::Store::new(&config.data_dir, None))
                .expect("language store without a source"),
            ),
            #[cfg(feature = "self-update")]
            updates: None,
        }
    }
    /// Serve the gateway's own updates as well.
    #[cfg(feature = "self-update")]
    pub fn with_updates(self, updates: Arc<crate::update::Updates>) -> Self {
        Self {
            updates: Some(updates),
            ..self
        }
    }
}
pub fn router_with_state(
    state: ApiState,
    config: &Config,
    ui: PreparedUi,
) -> anyhow::Result<Router> {
    let _ = config;
    let router = Router::new()
        .route("/v1/info", get(info))
        .route("/v1/health", get(health))
        .route("/v1/runtime", get(runtime))
        .route("/v1/logs", get(logs::logs))
        .route("/v1/artifacts", post(artifacts::upload))
        .route("/v1/artifacts/{id}", get(artifacts::download))
        .route("/v1/configuration", get(configuration))
        .route(
            "/v1/configuration/networks/validate",
            post(configuration_validation::network),
        )
        .route(
            "/v1/configuration/networks/review",
            post(configuration_validation::networks),
        )
        .route(
            "/v1/configuration/coordinators/discover",
            post(configuration_validation::discover),
        )
        .route(
            "/v1/configuration/coordinators/identify",
            post(configuration_validation::identify),
        )
        .route(
            "/v1/configuration/coordinators/read",
            post(configuration_validation::read),
        )
        .route(
            "/v1/configuration/connectors/review",
            post(configuration_validation::connectors),
        )
        .route("/v1/networks/{id}/topology", get(network_topology))
        .route("/v1/networks/{id}/checkup", get(network_checkup))
        .route("/v1/networks/{id}/traffic", get(network_traffic))
        .route("/v1/networks/{id}/settings", get(network_settings))
        .route("/v1/networks/{id}/batteries", get(network_batteries))
        .route("/v1/batteries", get(batteries))
        .route("/v1/radio-checks", get(radio_checks))
        .route("/v1/radio-checks/{id}", post(check_radio))
        .route("/v1/backup/live", post(live_backup))
        .route("/v1/catalogs", get(catalogs))
        .route("/v1/ui/languages", get(languages))
        .route("/v1/ui/settings", get(ui_settings).put(save_ui_settings))
        .route(
            "/v1/ui/languages/{locale}",
            axum::routing::put(install_language).delete(remove_language),
        )
        .route("/v1/configuration/previous", get(previous_configuration))
        .route(
            "/v1/configuration/form",
            get(configuration_validation::form),
        )
        .route(
            "/v1/configuration/validate",
            post(configuration_validation::validate),
        )
        .route("/v1/operations", post(submit).get(operations))
        .route("/v1/operations/{id}/cancel", post(cancel))
        .route("/v1/credentials/{principal}/revoke", post(revoke))
        .route("/v1/credentials", get(credentials).post(issue_credential))
        .route(
            "/v1/credentials/bootstrap",
            post(bootstrap_credential).get(bootstrap_metadata),
        )
        .route(
            "/v1/credentials/setup-code",
            post(sign_in::issue_setup_code),
        )
        .route(
            "/v1/session/password/change",
            post(sign_in::change_password),
        )
        .route("/v1/credentials/{principal}", get(credential))
        .route(
            "/v1/credentials/{principal}/rotate",
            post(rotate_credential),
        )
        .route("/v1/resources/{id}/state", get(resource_state))
        .route("/v1/resources/{id}/interview", get(resource_interview))
        .route("/v1/resources/{id}/signal", get(resource_signal))
        .route("/v1/resources/{id}/support", get(support::recording))
        .route("/v1/resources/{id}/support/draft", get(support::draft))
        .route("/v1/resources/{id}/support/bundle", get(support::bundle))
        .route("/v1/local-profiles", get(support::local_profiles))
        .route("/v1/local-profiles/validate", post(support::validate))
        .route("/v1/local-profiles/{id}", get(support::local_profile))
        .route(
            "/v1/resources/{id}/direct-control",
            get(resource_direct_control),
        )
        .route("/v1/direct-control", get(direct_controllers))
        .route(
            "/v1/resources/{id}/replacements",
            get(resource_replacements),
        )
        .route("/v1/ws", get(websocket))
        .route("/v1/schema", get(schema))
        .route("/v1/actions", get(actions))
        .route(
            "/v1/session",
            post(create_session)
                .get(current_session)
                .delete(delete_session),
        )
        .route("/v1/{collection}", get(collection))
        .route("/v1/{collection}/{id}", get(object));
    #[cfg(feature = "zha")]
    let router = if config.zha.enabled {
        router.route("/v1/zha/ws", get(zha_websocket))
    } else {
        router
    };
    #[cfg(feature = "self-update")]
    let router = update::routes(router, &state);
    let router = router
        .layer(DefaultBodyLimit::max(256 * 1024))
        .route_layer(middleware::from_fn(json_input_limit))
        .route_layer(middleware::from_fn_with_state(state.clone(), authorize))
        .merge(sign_in::router(state.clone()))
        .fallback(|| async { ApiError::new(404, "not_found", "API route not found") })
        .layer(middleware::from_fn(api_errors));
    let router = Router::new().nest("/api", router);
    #[cfg(feature = "mcp")]
    let router = if config.mcp.enabled {
        router.merge(crate::mcp::http::router(
            state.clone(),
            &config.mcp,
            ui.mcp_authorities,
        )?)
    } else {
        router
    };
    #[cfg(feature = "ui")]
    let router = if let Some(package) = ui.package {
        router
            .route("/languages/{file}", get(language_file))
            .fallback_service(package.router())
    } else {
        router
    };
    #[cfg(not(feature = "ui"))]
    let _ = ui;
    Ok(router
        .layer(middleware::from_fn_with_state(
            config.ui.embedding,
            security_headers,
        ))
        .with_state(state))
}
/// Select routes for each request, including requests on existing keep-alive connections.
pub fn reloadable(initial: Router) -> (Router, tokio::sync::watch::Sender<Router>) {
    use tower::ServiceExt;
    let (sender, receiver) = tokio::sync::watch::channel(initial);
    let router = Router::new().fallback_service(tower::service_fn(move |request| {
        let current = receiver.borrow().clone();
        current.oneshot(request)
    }));
    (router, sender)
}
/// Router inputs read before activation: the UI package and the MCP JWKS authorities.
pub struct PreparedUi {
    #[cfg(feature = "ui")]
    package: Option<crate::ui_assets::Package>,
    #[cfg(feature = "mcp")]
    mcp_authorities: Option<Vec<reqwest::Certificate>>,
}
/// Validate an enabled package once; keep no asset contents or idle verifier.
pub fn prepare_assets(config: &Config) -> anyhow::Result<PreparedUi> {
    #[cfg(feature = "ui")]
    let package = config
        .ui
        .enabled
        .then(|| crate::ui_assets::Package::load(crate::ui_assets::folder(config)))
        .transpose()?;
    #[cfg(feature = "mcp")]
    let mcp_authorities = if config.mcp.enabled {
        crate::mcp::http::authorities(&config.mcp)?
    } else {
        None
    };
    #[cfg(not(any(feature = "ui", feature = "mcp")))]
    let _ = config;
    Ok(PreparedUi {
        #[cfg(feature = "ui")]
        package,
        #[cfg(feature = "mcp")]
        mcp_authorities,
    })
}
async fn json_input_limit(request: axum::extract::Request, next: Next) -> Response {
    if artifact_upload(&request) {
        return next.run(request).await;
    }
    // Authentication and request admission run before collecting a body. The
    // reconstructed body reuses these bytes rather than copying their allocation.
    let (parts, body) = request.into_parts();
    let bytes = match axum::body::to_bytes(body, 256 * 1024).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return ApiError::new(
                413,
                "invalid_request",
                "request body exceeds 256 KiB or is incomplete",
            )
            .into_response();
        }
    };
    if !crate::json_input::allowed(&bytes) {
        return ApiError::new(400, "invalid_request", "JSON nesting exceeds 32").into_response();
    }
    next.run(axum::extract::Request::from_parts(
        parts,
        axum::body::Body::from(bytes),
    ))
    .await
}
async fn api_errors(request: axum::extract::Request, next: Next) -> Response {
    let response = next.run(request).await;
    let status = response.status();
    if (status.is_client_error() || status.is_server_error())
        && !response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("application/json"))
    {
        return ApiError::new(
            status.as_u16(),
            "invalid_request",
            status.canonical_reason().unwrap_or("request failed"),
        )
        .into_response();
    }
    response
}
async fn security_headers(
    State(embedding): State<crate::config::Embedding>,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    let ancestors = frame_ancestors(embedding, request.headers());
    let seconds = if artifact_upload(&request) {
        crate::artifacts::TRANSFER_SECONDS
    } else {
        30
    };
    let mut response =
        match tokio::time::timeout(Duration::from_secs(seconds), next.run(request)).await {
            Ok(response) => response,
            Err(_) => ApiError::new(408, "request_timeout", "request exceeded its time budget")
                .into_response(),
        };
    let h = response.headers_mut();
    h.insert("x-content-type-options", "nosniff".parse().unwrap());
    h.insert("referrer-policy", "no-referrer".parse().unwrap());
    // `ancestors` holds only source characters (see `frame_ancestors`), so it is a valid value.
    h.insert("content-security-policy",format!("default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self' data:; frame-ancestors {ancestors}; base-uri 'none'; form-action 'self'").parse().unwrap());
    response
}
/// The `frame-ancestors` sources of one response. With `same_host` they name the host the
/// browser asked for, on any port and over HTTP or HTTPS; the name comes from the request,
/// because a gateway does not know the names and addresses it is reached by. A request
/// without a host, or with one a source cannot express (an IPv6 literal), gets `'none'`.
fn frame_ancestors(embedding: crate::config::Embedding, headers: &HeaderMap) -> String {
    let host = headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.rsplit_once(':').map_or(v, |(name, _)| name))
        .filter(|name| {
            name.len() <= 253
                && name.split('.').all(|label| {
                    !label.is_empty()
                        && label
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
        });
    match (embedding, host) {
        (crate::config::Embedding::SameHost, Some(name)) => {
            format!("'self' http://{name}:* https://{name}:*")
        }
        _ => "'none'".into(),
    }
}
fn artifact_upload(request: &axum::extract::Request) -> bool {
    request.method() == axum::http::Method::POST
        && matches!(request.uri().path(), "/v1/artifacts" | "/api/v1/artifacts")
}
async fn authorize(
    State(state): State<ApiState>,
    mut request: axum::extract::Request,
    next: Next,
) -> Response {
    let Ok(_permit) = state.requests.clone().try_acquire_owned() else {
        return ApiError::new(429, "resource_limit", "too many concurrent requests")
            .into_response();
    };
    let headers = request.headers();
    let source = request
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|c| c.0.ip())
        .unwrap_or(std::net::IpAddr::from([127, 0, 0, 1]));
    if !same_origin(headers) {
        return ApiError::new(403, "origin_denied", "cross-origin request denied").into_response();
    }
    let local_bootstrap = local_recovery_path(request.uri().path())
        && request
            .extensions()
            .get::<crate::server::PeerUid>()
            .is_some_and(|peer| peer.0 == 0 || peer.0 == state.administrator_uid);
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    let principal = if let Some(peer) = request.extensions().get::<crate::server::PeerUid>() {
        let bootstrap = local_recovery_path(request.uri().path())
            && (peer.0 == 0 || peer.0 == state.administrator_uid);
        match bootstrap.then(|| "admin".to_owned()).or_else(|| {
            state
                .unix_peers
                .get(&peer.0.to_string())
                .cloned()
                .or_else(|| (peer.0 == state.administrator_uid).then(|| "admin".to_owned()))
        }) {
            Some(principal) => Principal(principal, None),
            None => {
                return ApiError::new(401, "unauthenticated", "Unix peer UID is not mapped")
                    .into_response();
            }
        }
    } else if let Some(token) = token {
        let hash: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        match state.app.call("", Action::Authenticate(hash)).await {
            Ok(value) => {
                match serde_json::from_value::<crate::credentials::Authentication>(value) {
                    Ok(identity) => {
                        let authority = identity.authority();
                        Principal(identity.principal, Some(authority))
                    }
                    Err(_) => return ApiError::unavailable().into_response(),
                }
            }
            Err(error) if error.status != 401 => return error.into_response(),
            Err(_) => {
                if !state.limits.lock().unwrap().failure(source) {
                    return rate_limit().into_response();
                }
                return ApiError::new(401, "unauthenticated", "invalid credentials")
                    .into_response();
            }
        }
    } else {
        let valid = {
            let mut sessions = state.sessions.lock().unwrap();
            sessions.retain(|_, s| {
                s.created.elapsed() < Duration::from_secs(8 * 3600)
                    && s.last_used.elapsed() < Duration::from_secs(30 * 60)
            });
            session_hash(headers)
                .and_then(|key| sessions.get_mut(&key))
                .map(|s| {
                    let csrf_ok = if ["GET", "HEAD"].contains(&request.method().as_str()) {
                        true
                    } else {
                        headers
                            .get("x-csrf-token")
                            .and_then(|h| h.to_str().ok())
                            .is_some_and(|t| {
                                let hash: [u8; 32] = Sha256::digest(t.as_bytes()).into();
                                bool::from(hash.ct_eq(&s.csrf_hash))
                            })
                    };
                    if csrf_ok {
                        s.last_used = Instant::now();
                    }
                    (csrf_ok, Principal(s.principal.clone(), s.generation))
                })
        };
        match valid {
            Some((true, principal)) => principal,
            Some((false, _)) => {
                return ApiError::new(403, "csrf_denied", "session-bound CSRF token required")
                    .into_response();
            }
            None => {
                // An initial browser session check has no credential to verify.
                // Keep it bounded without spending the invalid-credential budget.
                let probe = request.method() == "GET"
                    && matches!(request.uri().path(), "/v1/session" | "/api/v1/session")
                    && !headers.contains_key("authorization")
                    && session_hash(headers).is_none();
                if probe {
                    if !state.limits.lock().unwrap().session_probe() {
                        return rate_limit().into_response();
                    }
                    return ApiError::new(401, "unauthenticated", "browser session required")
                        .into_response();
                }
                if !state.limits.lock().unwrap().failure(source) {
                    return rate_limit().into_response();
                }
                return ApiError::new(401, "unauthenticated", "credentials required")
                    .into_response();
            }
        }
    };
    let mut scoped = state.clone();
    scoped.app = scoped.app.with_credential(principal.0.clone(), principal.1);
    if !local_bootstrap && let Err(error) = scoped.app.call(&principal.0, Action::Authorize).await {
        return error.into_response();
    }
    if !state.limits.lock().unwrap().request(&principal.0) {
        return rate_limit().into_response();
    }
    request.extensions_mut().insert(principal);
    request.extensions_mut().insert(scoped);
    let mut response = next.run(request).await;
    if !response.headers().contains_key("cache-control") {
        response
            .headers_mut()
            .insert("cache-control", "no-store".parse().unwrap());
    }
    response
}
/// Local administrator recovery routes remain usable after the admin token expires.
fn local_recovery_path(path: &str) -> bool {
    matches!(
        path,
        "/v1/credentials/bootstrap"
            | "/api/v1/credentials/bootstrap"
            | "/v1/credentials/setup-code"
            | "/api/v1/credentials/setup-code"
    )
}
fn same_origin(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get("origin") else {
        return true;
    };
    let host = headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    origin
        .to_str()
        .ok()
        .is_some_and(|o| o == format!("http://{host}") || o == format!("https://{host}"))
}
fn session_hash(headers: &HeaderMap) -> Option<[u8; 32]> {
    headers
        .get("cookie")?
        .to_str()
        .ok()?
        .split(';')
        .find_map(|p| p.trim().strip_prefix("zeesm_session="))
        .map(|v| Sha256::digest(v.as_bytes()).into())
}
#[derive(Clone)]
struct Principal(String, Option<crate::credentials::Authority>);
fn rate_limit() -> ApiError {
    ApiError::new(429, "rate_limit", "request budget exhausted; retry later")
}
async fn create_session(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    if !headers.contains_key("authorization") || principal.1.is_none() {
        return Err(ApiError::new(
            403,
            "denied",
            "session creation requires an API credential",
        ));
    }
    let access = s.app.call(&principal.0, Action::Access).await?;
    open_session(&s, principal, &access)
}
/// Exchange verified authority for a private cookie session.
fn open_session(s: &ApiState, principal: Principal, access: &Value) -> ApiResult<Response> {
    let session = hex::encode(rand::random::<[u8; 32]>());
    let csrf = hex::encode(rand::random::<[u8; 32]>());
    let mut sessions = s.sessions.lock().unwrap();
    sessions.retain(|_, v| {
        v.created.elapsed() < Duration::from_secs(8 * 3600)
            && v.last_used.elapsed() < Duration::from_secs(30 * 60)
    });
    if sessions.len() >= 64 {
        return Err(ApiError::new(
            429,
            "resource_limit",
            "session quota reached",
        ));
    }
    sessions.insert(
        Sha256::digest(session.as_bytes()).into(),
        Session {
            principal: principal.0,
            generation: principal.1,
            csrf_hash: Sha256::digest(csrf.as_bytes()).into(),
            csrf: csrf.clone(),
            created: Instant::now(),
            last_used: Instant::now(),
        },
    );
    let mut response = Json(json!({"csrf_token":csrf,"expires_in":28800,"principal":access["principal"],"scopes":access["scopes"]})).into_response();
    response.headers_mut().insert(
        "set-cookie",
        session_cookie(&session, s.plain_http).parse().unwrap(),
    );
    Ok(response)
}
/// The session cookie. Browsers keep a `Secure` cookie only from HTTPS or localhost, so a
/// gateway that serves plain HTTP on a local network (`[api] plain_http`) leaves it out.
fn session_cookie(session: &str, plain_http: bool) -> String {
    let secure = if plain_http { "" } else { " Secure;" };
    format!("zeesm_session={session}; Path=/; HttpOnly;{secure} SameSite=Strict; Max-Age=28800")
}
async fn credentials(
    Extension(s): Extension<ApiState>,
    Extension(caller): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        s.app
            .call(&caller.0, Action::CredentialMetadata(None))
            .await?,
    ))
}
async fn credential(
    Extension(s): Extension<ApiState>,
    Extension(caller): Extension<Principal>,
    Path(principal): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        s.app
            .call(&caller.0, Action::CredentialMetadata(Some(principal)))
            .await?,
    ))
}
async fn issue_credential(
    Extension(s): Extension<ApiState>,
    Extension(caller): Extension<Principal>,
    Json(request): Json<crate::credentials::Issue>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        s.app
            .call(&caller.0, Action::IssueCredential(request))
            .await?,
    ))
}
async fn rotate_credential(
    Extension(s): Extension<ApiState>,
    Extension(caller): Extension<Principal>,
    Path(principal): Path<String>,
    Json(request): Json<crate::credentials::Rotate>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        s.app
            .call(
                &caller.0,
                Action::RotateCredential {
                    principal,
                    request,
                    bootstrap: false,
                },
            )
            .await?,
    ))
}
async fn bootstrap_metadata(
    Extension(s): Extension<ApiState>,
    Extension(caller): Extension<Principal>,
    peer: Option<Extension<crate::server::PeerUid>>,
) -> ApiResult<Json<Value>> {
    if !peer.is_some_and(|Extension(peer)| peer.0 == 0 || peer.0 == s.administrator_uid) {
        return Err(ApiError::new(
            403,
            "permission_denied",
            "bootstrap requires the local administrator UID",
        ));
    }
    Ok(Json(
        s.app.call(&caller.0, Action::BootstrapMetadata).await?,
    ))
}
async fn bootstrap_credential(
    Extension(s): Extension<ApiState>,
    Extension(caller): Extension<Principal>,
    peer: Option<Extension<crate::server::PeerUid>>,
    Json(request): Json<crate::credentials::Rotate>,
) -> ApiResult<Json<Value>> {
    if !peer.is_some_and(|Extension(peer)| peer.0 == 0 || peer.0 == s.administrator_uid) {
        return Err(ApiError::new(
            403,
            "permission_denied",
            "bootstrap requires the local administrator UID",
        ));
    }
    Ok(Json(
        s.app
            .call(
                &caller.0,
                Action::RotateCredential {
                    principal: "admin".into(),
                    request,
                    bootstrap: true,
                },
            )
            .await?,
    ))
}
async fn current_session(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
) -> ApiResult<Json<Value>> {
    let key = session_hash(&headers)
        .ok_or_else(|| ApiError::new(401, "unauthenticated", "browser session required"))?;
    let access = s.app.call(&principal.0, Action::Access).await?;
    let sessions = s.sessions.lock().unwrap();
    let session = sessions
        .get(&key)
        .filter(|v| {
            v.principal == principal.0
                && v.generation == principal.1
                && v.created.elapsed() < Duration::from_secs(8 * 3600)
                && v.last_used.elapsed() < Duration::from_secs(30 * 60)
        })
        .ok_or_else(|| ApiError::new(401, "unauthenticated", "browser session expired"))?;
    Ok(Json(
        json!({"csrf_token":session.csrf,"expires_in":(8*3600)-session.created.elapsed().as_secs(),"principal":access["principal"],"scopes":access["scopes"]}),
    ))
}
async fn delete_session(Extension(s): Extension<ApiState>, headers: HeaderMap) -> StatusCode {
    if let Some(hash) = session_hash(&headers) {
        s.sessions.lock().unwrap().remove(&hash);
    }
    StatusCode::NO_CONTENT
}
async fn query(
    state: &ApiState,
    principal: &str,
    name: &str,
    id: Option<String>,
    params: PageQuery,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        state
            .app
            .call(
                principal,
                Action::Query {
                    collection: name.into(),
                    id,
                    limit: params.limit.unwrap_or(100),
                    cursor: params.cursor,
                },
            )
            .await?,
    ))
}
async fn info(
    Extension(s): Extension<ApiState>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    query(&s, &p.0, "info", None, PageQuery::default()).await
}
async fn health(
    Extension(s): Extension<ApiState>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    query(&s, &p.0, "health", None, PageQuery::default()).await
}
async fn runtime(
    Extension(s): Extension<ApiState>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    query(&s, &p.0, "runtime", None, PageQuery::default()).await
}
async fn configuration(
    Extension(s): Extension<ApiState>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    query(&s, &p.0, "configuration", None, PageQuery::default()).await
}
async fn languages(
    Extension(s): Extension<ApiState>,
    Extension(p): Extension<Principal>,
    Query(query): Query<LanguageQuery>,
) -> ApiResult<Json<Value>> {
    s.app.call(&p.0, Action::RequireScope("read")).await?;
    let installed = s
        .languages
        .installed()
        .await
        .map_err(|_| ApiError::unavailable())?;
    let available = if query.available.unwrap_or(false) && s.languages.configured() {
        s.app.call(&p.0, Action::ConfigurationAccess).await?;
        Some(s.languages.available().await.map_err(|error| {
            ApiError::new(502, "language_source_unavailable", error.to_string())
        })?)
    } else {
        None
    };
    Ok(Json(json!({
        "source_configured": s.languages.configured(),
        "installed": installed,
        "available": available,
    })))
}
async fn ui_settings(
    Extension(s): Extension<ApiState>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<crate::ui_settings::Stored>> {
    Ok(Json(s.app.ui_settings(&p.0).await?))
}
async fn save_ui_settings(
    Extension(s): Extension<ApiState>,
    Extension(p): Extension<Principal>,
    Json(update): Json<crate::ui_settings::Update>,
) -> ApiResult<Json<crate::ui_settings::Stored>> {
    Ok(Json(s.app.save_ui_settings(&p.0, update).await?))
}
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct LanguageQuery {
    available: Option<bool>,
}
async fn install_language(
    Extension(s): Extension<ApiState>,
    Extension(p): Extension<Principal>,
    Path(locale): Path<String>,
) -> ApiResult<Json<Value>> {
    s.app.call(&p.0, Action::ConfigurationAccess).await?;
    if !crate::ui_languages::valid_locale(&locale) {
        return Err(ApiError::invalid("unsupported language"));
    }
    let entry = s
        .languages
        .install(&locale)
        .await
        .map_err(|error| ApiError::new(422, "language_pack_rejected", error.to_string()))?;
    Ok(Json(json!({ "installed": entry })))
}
async fn remove_language(
    Extension(s): Extension<ApiState>,
    Extension(p): Extension<Principal>,
    Path(locale): Path<String>,
) -> ApiResult<Json<Value>> {
    s.app.call(&p.0, Action::ConfigurationAccess).await?;
    if !crate::ui_languages::valid_locale(&locale) {
        return Err(ApiError::invalid("unsupported language"));
    }
    let removed = s
        .languages
        .remove(&locale)
        .await
        .map_err(|_| ApiError::unavailable())?;
    Ok(Json(json!({ "removed": removed })))
}
/// Installed packs and their index, readable before sign-in like the UI assets.
#[cfg(feature = "ui")]
async fn language_file(
    axum::extract::State(s): axum::extract::State<ApiState>,
    Path(file): Path<String>,
) -> Response {
    let installed = file == "index.json"
        || file
            .strip_suffix(".json")
            .is_some_and(crate::ui_languages::valid_locale);
    let bytes = if installed {
        tokio::fs::read(s.languages.directory().join(&file))
            .await
            .ok()
    } else {
        None
    };
    match bytes {
        Some(bytes) if bytes.len() <= crate::ui_languages::PACK_BYTES => (
            [
                (axum::http::header::CONTENT_TYPE, "application/json"),
                (axum::http::header::CACHE_CONTROL, "no-cache"),
            ],
            bytes,
        )
            .into_response(),
        _ if file == "index.json" => (
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            r#"{"schema_version":1,"languages":[]}"#,
        )
            .into_response(),
        _ => ApiError::new(404, "not_found", "language pack not installed").into_response(),
    }
}
async fn catalogs(
    Extension(s): Extension<ApiState>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    query(&s, &p.0, "catalogs", None, PageQuery::default()).await
}
async fn previous_configuration(
    Extension(s): Extension<ApiState>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    query(
        &s,
        &p.0,
        "configuration.previous",
        None,
        PageQuery::default(),
    )
    .await
}
async fn collection(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    Path(c): Path<String>,
    Query(p): Query<PageQuery>,
) -> ApiResult<Json<Value>> {
    query(&s, &principal.0, &c, None, p).await
}
async fn object(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    Path((c, id)): Path<(String, String)>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let Json(value) = query(&s, &principal.0, &c, Some(id), PageQuery::default()).await?;
    representation::object(&headers, &value)
}
async fn operations(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    Query(p): Query<PageQuery>,
) -> ApiResult<Json<Value>> {
    query(&s, &principal.0, "operations", None, p).await
}
async fn network_topology(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    Query(p): Query<PageQuery>,
) -> ApiResult<Json<Value>> {
    query(&s, &principal.0, "topology", Some(id), p).await
}
/// Plain advice computed from data the gateway already holds; no radio work.
async fn network_checkup(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    query(&s, &principal.0, "checkup", Some(id), PageQuery::default()).await
}
/// Traffic statistics and their findings, while the network's setting is on; no radio work.
async fn network_traffic(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    query(&s, &principal.0, "traffic", Some(id), PageQuery::default()).await
}
/// One network's settings with each option's limits, default, availability and how a change
/// applies; connection settings only with configuration authority.
async fn network_settings(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    query(
        &s,
        &principal.0,
        "network_settings",
        Some(id),
        PageQuery::default(),
    )
    .await
}
async fn batteries(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    Query(p): Query<PageQuery>,
) -> ApiResult<Json<Value>> {
    let limit = p.limit.unwrap_or(100);
    let page = s.app.battery_planner(&principal.0, None, limit, p.cursor);
    Ok(Json(page.await?))
}
async fn network_batteries(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    Query(p): Query<PageQuery>,
) -> ApiResult<Json<Value>> {
    let (app, limit) = (&s.app, p.limit.unwrap_or(100));
    let page = app.battery_planner(&principal.0, Some(id), limit, p.cursor);
    Ok(Json(page.await?))
}
async fn resource_state(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    Query(p): Query<PageQuery>,
) -> ApiResult<Json<Value>> {
    query(&s, &principal.0, "state", Some(id), p).await
}
async fn resource_interview(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    query(
        &s,
        &principal.0,
        "interviews",
        Some(id),
        PageQuery::default(),
    )
    .await
}
/// When the device was last heard and its last-hop reception: runtime state, no radio work.
async fn resource_signal(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    query(&s, &principal.0, "signal", Some(id), PageQuery::default()).await
}
async fn resource_direct_control(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    query(
        &s,
        &principal.0,
        "direct-control",
        Some(id),
        PageQuery::default(),
    )
    .await
}
async fn resource_replacements(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    query(
        &s,
        &principal.0,
        "replacements",
        Some(id),
        PageQuery::default(),
    )
    .await
}
async fn direct_controllers(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    query(
        &s,
        &principal.0,
        "direct-control",
        None,
        PageQuery::default(),
    )
    .await
}
async fn submit(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    Json(request): Json<OperationRequest>,
) -> ApiResult<impl IntoResponse> {
    Ok((
        StatusCode::ACCEPTED,
        Json(s.app.call(&principal.0, Action::Submit(request)).await?),
    ))
}
/// A live copy of the gateway's data into its data directory (`backup_live`), with a live
/// checkpoint of each running network first.
async fn live_backup(
    Extension(s): Extension<ApiState>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        crate::backup_live::into_data_folder(&s.app, &p.0).await?,
    ))
}
async fn radio_checks(
    Extension(s): Extension<ApiState>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    Ok(Json(s.app.call(&p.0, Action::RadioChecks).await?))
}
/// Runs a read-only firmware check of one configured radio and returns its result.
async fn check_radio(
    Extension(s): Extension<ApiState>,
    Extension(p): Extension<Principal>,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    Ok(Json(s.app.radio_checks.check(&s.app, &p.0, id).await?))
}
async fn cancel(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<Uuid>,
    Json(request): Json<CancellationRequest>,
) -> ApiResult<impl IntoResponse> {
    Ok((
        StatusCode::ACCEPTED,
        Json(
            s.app
                .call(
                    &principal.0,
                    Action::Cancel {
                        operation: id,
                        request,
                    },
                )
                .await?,
        ),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActionQuery {
    target_kind: String,
    target_id: String,
}
async fn actions(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    Query(q): Query<ActionQuery>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        s.app
            .call(
                &principal.0,
                Action::Discover(Target {
                    kind: q.target_kind,
                    id: q.target_id.to_string(),
                }),
            )
            .await?,
    ))
}
async fn schema(headers: HeaderMap) -> Response {
    let schema = crate::schema::document();
    let unchanged = representation::matches(&headers, &schema.etag);
    let mut response = if unchanged {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        ([("content-type", "application/json")], schema.body.clone()).into_response()
    };
    response
        .headers_mut()
        .insert("etag", schema.etag.parse().unwrap());
    response.headers_mut().insert(
        "cache-control",
        "private, max-age=0, must-revalidate".parse().unwrap(),
    );
    response
}
async fn revoke(
    Extension(s): Extension<ApiState>,
    Extension(caller): Extension<Principal>,
    Path(principal): Path<String>,
    Json(request): Json<CancellationRequest>,
) -> ApiResult<impl IntoResponse> {
    Ok((
        StatusCode::ACCEPTED,
        Json(
            s.app
                .call(&caller.0, Action::Revoke { principal, request })
                .await?,
        ),
    ))
}
/// Open WebSocket streams per dialect (native, ZHA) for the on-demand connector status.
pub(crate) static STREAMS: [std::sync::atomic::AtomicUsize; 2] = [
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
];
struct Open(&'static std::sync::atomic::AtomicUsize);
impl Open {
    fn new(dialect: Dialect) -> Self {
        let count = &STREAMS[usize::from(dialect.is_zha())];
        count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self(count)
    }
}
impl Drop for Open {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}
#[derive(Clone, Copy)]
enum Dialect {
    Native,
    #[cfg(feature = "zha")]
    Zha,
}
impl Dialect {
    fn is_zha(self) -> bool {
        match self {
            Self::Native => false,
            #[cfg(feature = "zha")]
            Self::Zha => true,
        }
    }
    fn protocol(self) -> &'static str {
        if self.is_zha() {
            "zeesm.zha.v1"
        } else {
            "zeesm.v1"
        }
    }
    fn method(self, method: &str) -> &str {
        if !self.is_zha() {
            return if matches!(method, "hello" | "manage.submit") {
                ""
            } else {
                method
            };
        }
        match method {
            "zha.hello" => "hello",
            "zha.inventory.page" => "inventory.page",
            "zha.state.get" => "state.get",
            "zha.actions.list" => "actions.list",
            "zha.command" => "operations.submit",
            "zha.manage" => "manage.submit",
            "zha.operations.get" => "operations.get",
            "zha.operations.cancel" => "operations.cancel",
            "zha.subscribe" => "stream.subscribe",
            "zha.unsubscribe" => "stream.unsubscribe",
            _ => "",
        }
    }
    fn event(self, suffix: &str) -> String {
        format!(
            "{}.{}",
            if self.is_zha() { "zha" } else { "stream" },
            suffix
        )
    }
    fn query(
        self,
        collection: String,
        id: Option<String>,
        limit: usize,
        cursor: Option<String>,
    ) -> Action {
        #[cfg(feature = "zha")]
        if self.is_zha() {
            return Action::Zha(crate::zha::Request::Query {
                collection,
                id,
                limit,
                cursor,
            });
        }
        Action::Query {
            collection,
            id,
            limit,
            cursor,
        }
    }
    fn changes(self, after: Option<Cursor>, filter: crate::stream_filter::Filter) -> Action {
        #[cfg(feature = "zha")]
        if self.is_zha() {
            return Action::Zha(crate::zha::Request::Changes { after, filter });
        }
        Action::FilteredChanges { after, filter }
    }
    fn submit(self, request: OperationRequest, manage: bool) -> Action {
        #[cfg(feature = "zha")]
        if self.is_zha() {
            return Action::Zha(crate::zha::Request::Submit { request, manage });
        }
        let _ = manage;
        Action::Submit(request)
    }
}
#[cfg(feature = "zha")]
async fn zha_websocket(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> ApiResult<Response> {
    upgrade(s, principal, headers, ws, Dialect::Zha).await
}
async fn websocket(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> ApiResult<Response> {
    upgrade(s, principal, headers, ws, Dialect::Native).await
}
async fn upgrade(
    s: ApiState,
    principal: Principal,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
    dialect: Dialect,
) -> ApiResult<Response> {
    if !headers
        .get("sec-websocket-protocol")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|s| s.trim() == dialect.protocol()))
    {
        return Err(ApiError::invalid(format!(
            "{} WebSocket subprotocol required",
            dialect.protocol()
        )));
    }
    let permit = s
        .streams
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError::new(429, "resource_limit", "stream quota reached"))?;
    Ok(ws
        .protocols([dialect.protocol()])
        .max_message_size(256 * 1024)
        .on_upgrade(move |socket| async move {
            let _permit = permit;
            let _open = Open::new(dialect);
            ws_loop(s, principal.0, socket, dialect).await;
        }))
}
async fn send(socket: &mut WebSocket, value: Value) -> bool {
    let Ok(bytes) = representation::encode(&value) else {
        return false;
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return false;
    };
    send_text(socket, text).await
}
async fn send_text(socket: &mut WebSocket, text: String) -> bool {
    if text.len() > 256 * 1024 {
        return false;
    }
    tokio::time::timeout(
        Duration::from_secs(10),
        socket.send(Message::Text(text.into())),
    )
    .await
    .is_ok_and(|r| r.is_ok())
}
async fn ws_loop(state: ApiState, principal: String, mut socket: WebSocket, dialect: Dialect) {
    #[allow(unused_mut)]
    let mut negotiated = !dialect.is_zha();
    let negotiation_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut subscriptions: BTreeMap<Uuid, (Cursor, crate::stream_filter::Filter)> = BTreeMap::new();
    // At most one log follower; it counts toward the eight subscriptions of a connection.
    let mut follow: Option<logs::Follow> = None;
    let mut updates = state.app.updates();
    let _following = state.app.follow();
    let mut ping = tokio::time::interval(Duration::from_secs(30));
    let mut awaiting_pong: Option<tokio::time::Instant> = None;
    loop {
        tokio::select! {
            _=tokio::time::sleep_until(negotiation_deadline),if !negotiated=>break,
            msg=socket.next()=>{
                let Some(Ok(msg))=msg else{break;};
                match msg {
                    Message::Pong(_)=>{awaiting_pong=None;continue;},Message::Close(_)=>break,Message::Ping(v)=>{if socket.send(Message::Pong(v)).await.is_err(){break;}continue;},
                    Message::Text(text)=>{
                        if !crate::json_input::allowed(text.as_bytes()) {if !send(&mut socket,json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"JSON nesting exceeds 32"}})).await {break;}continue;}
                        let value:Value=match serde_json::from_str(&text){Ok(v)=>v,Err(_)=>{if !send(&mut socket,json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}})).await{break;}continue;}};
                        let id=value.get("id").cloned().unwrap_or(Value::Null);
                        if !value.is_object() || value["jsonrpc"]!="2.0" || !id.is_string(){if !send(&mut socket,json!({"jsonrpc":"2.0","id":null,"error":{"code":-32600,"message":"Invalid request"}})).await{break;}continue;}
                        let p=&value["params"];let method=dialect.method(value["method"].as_str().unwrap_or(""));
                        let admitted=state.limits.lock().unwrap().request(&principal);
                        let result=if !admitted {Err(rate_limit())} else if !negotiated && method!="hello" {Err(ApiError::new(409,"negotiation_required","zha.hello required before other methods"))} else {match method {
                            #[cfg(feature="zha")]
                            "hello" if dialect.is_zha()=>{let result=state.app.call(&principal,dialect.query("info".into(),None,100,None)).await.and_then(|info|crate::zha::hello(p,info));if result.is_ok(){negotiated=true;}result},
                            "server.info"=>state.app.call(&principal,dialect.query("info".into(),None,100,None)).await,
                            "inventory.page"=>state.app.call(&principal,dialect.query(p["collection"].as_str().unwrap_or("resources").into(),None,p["limit"].as_u64().unwrap_or(100)as usize,p["cursor"].as_str().map(String::from))).await,
                            "network.map.get"=>state.app.call(&principal,Action::Query{collection:"topology".into(),id:p["network_id"].as_str().map(String::from),limit:p["limit"].as_u64().unwrap_or(100)as usize,cursor:p["cursor"].as_str().map(String::from)}).await,
                            "network.checkup.get"=>state.app.call(&principal,Action::Query{collection:"checkup".into(),id:p["network_id"].as_str().map(String::from),limit:100,cursor:None}).await,
                            "network.traffic.get"=>state.app.call(&principal,Action::Query{collection:"traffic".into(),id:p["network_id"].as_str().map(String::from),limit:100,cursor:None}).await,
                            "network.settings.get"=>state.app.call(&principal,Action::Query{collection:"network_settings".into(),id:p["network_id"].as_str().map(String::from),limit:100,cursor:None}).await,
                            "state.get"=>state.app.call(&principal,dialect.query("state".into(),p["resource_id"].as_str().map(String::from),p["limit"].as_u64().unwrap_or(100)as usize,p["cursor"].as_str().map(String::from))).await,
                            "operations.get"=>state.app.call(&principal,dialect.query("operations".into(),p["operation_id"].as_str().map(String::from),100,None)).await,
                            "actions.list"=>match serde_json::from_value::<Target>(p["target"].clone()){Ok(t)=>state.app.call(&principal,Action::Discover(t)).await,Err(_)=>Err(ApiError::invalid("target required"))},
                            "operations.submit"|"manage.submit"=>match serde_json::from_value(p.clone()){Ok(r)=>state.app.call(&principal,dialect.submit(r,method=="manage.submit")).await,Err(_)=>Err(ApiError::invalid("invalid operation envelope"))},
                            "operations.cancel"=>cancel_rpc(&state,&principal,p).await,
                            "stream.unsubscribe"=>{
                                if p.as_object().is_none_or(|m|m.len()!=1){Err(ApiError::invalid("subscription_id required"))}
                                else if let Some(sid)=p["subscription_id"].as_str().and_then(|v|v.parse::<Uuid>().ok()){subscriptions.remove(&sid);Ok(json!({}))}
                                else{Err(ApiError::invalid("invalid subscription_id"))}
                            },
                            "stream.subscribe"=>if subscriptions.len()+usize::from(follow.is_some())>=8{Err(ApiError::new(429,"resource_limit","eight subscriptions per connection"))}else{match subscribe(&state,&principal,&mut socket,&id,p,dialect).await {Ok(Some((sid,at,filter)))=>{subscriptions.insert(sid,(at,filter));continue;},Ok(None)=>continue,Err(error)=>Err(error)}},
                            "logs.follow"=>if follow.is_some(){Err(ApiError::new(409,"log_follow_active","this connection already follows the log"))}else if subscriptions.len()>=8{Err(ApiError::new(429,"resource_limit","eight subscriptions per connection"))}else{logs::Follow::start(&state,&principal,p).await.map(|(started,result)|{follow=Some(started);result})},
                            "logs.unfollow"=>match p.as_object().filter(|m|m.len()==1).and_then(|m|m.get("subscription_id")).and_then(Value::as_str).and_then(|v|v.parse::<Uuid>().ok()) {
                                Some(sid) if follow.as_ref().is_some_and(|f|f.id==sid)=>{follow=None;Ok(json!({}))},
                                Some(_)=>Err(ApiError::new(404,"not_found","no such log follower")),
                                None=>Err(ApiError::invalid("subscription_id required")),
                            },
                            _=>{if !send(&mut socket,json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found"}})).await{break;}continue;}
                        }}; let response=match result{Ok(result)=>json!({"jsonrpc":"2.0","id":id,"result":result}),Err(error)=>json!({"jsonrpc":"2.0","id":id,"error":{"code":if error.code=="invalid_arguments"{-32602}else{-32000},"message":error.message,"data":error}})};
                        if !send(&mut socket,response).await{break;}
                    }
                    _=>break,
                }
            }
            changed=updates.changed(),if !subscriptions.is_empty()=>{
                if changed.is_err(){break;}
                let mut failed=false;
                for (sid,(cursor,filter)) in &mut subscriptions {
                    match replay_changes(&state,&principal,&mut socket,*sid,cursor.clone(),filter,dialect).await {
                        Ok(at)=>{*cursor=at;}
                        Err(error)=>{let _=send(&mut socket,json!({"jsonrpc":"2.0","method":dialect.event("gap"),"params":{"subscription_id":sid,"reason":gap_reason(&error)}})).await;failed=true;break;}
                    }
                }
                if failed {break;}
            }
            _=logs::wait(&mut follow),if follow.is_some()=>{
                if let Some(active)=follow.as_mut() {
                    match active.deliver(&state,&principal,&mut socket).await {
                        logs::Delivery::Continue=>{},
                        logs::Delivery::Closed=>{follow=None;},
                        logs::Delivery::Failed=>break,
                    }
                }
            }
            _=async{if let Some(start)=awaiting_pong{tokio::time::sleep_until(start+Duration::from_secs(10)).await;}else{std::future::pending::<()>().await;}}=>break,
            _=ping.tick()=>{if state.app.call(&principal,Action::Authorize).await.is_err(){break;}
                if socket.send(Message::Ping(vec![].into())).await.is_err(){break;}awaiting_pong=Some(tokio::time::Instant::now());}
        }
    }
}

async fn cancel_rpc(state: &ApiState, principal: &str, params: &Value) -> ApiResult<Value> {
    let mut p = params.clone();
    let object = p
        .as_object_mut()
        .ok_or_else(|| ApiError::invalid("object parameters required"))?;
    let operation = object
        .remove("operation_id")
        .and_then(|v| v.as_str().and_then(|v| v.parse::<Uuid>().ok()))
        .ok_or_else(|| ApiError::invalid("operation_id required"))?;
    let request = serde_json::from_value::<CancellationRequest>(p)
        .map_err(|_| ApiError::invalid("invalid cancellation envelope"))?;
    state
        .app
        .call(principal, Action::Cancel { operation, request })
        .await
}

async fn subscribe(
    state: &ApiState,
    principal: &str,
    socket: &mut WebSocket,
    id: &Value,
    params: &Value,
    dialect: Dialect,
) -> ApiResult<Started> {
    if params.as_object().is_none_or(|p| {
        p.keys().any(|k| {
            !matches!(k.as_str(), "filter" | "after") && (dialect.is_zha() || k != "snapshot")
        })
    }) {
        return Err(ApiError::invalid(
            "subscribe requires filter and optional after and snapshot",
        ));
    }
    let filter: crate::stream_filter::Filter =
        serde_json::from_value(params.get("filter").cloned().unwrap_or_else(|| json!({})))
            .map_err(|_| ApiError::invalid("invalid stream filter"))?;
    let after = params
        .get("after")
        .cloned()
        .map(serde_json::from_value::<Cursor>)
        .transpose()
        .map_err(|_| ApiError::invalid("invalid cursor"))?;
    let snapshot = match params.get("snapshot") {
        None => true,
        Some(Value::Bool(snapshot)) => *snapshot,
        Some(_) => return Err(ApiError::invalid("snapshot must be a boolean")),
    };
    if !snapshot {
        return subscribe_live(state, principal, socket, id, filter, after).await;
    }
    if !dialect.is_zha() && after.is_none() {
        return subscribe_frozen(state, principal, socket, id, filter, false).await;
    }
    let mut lease = if after.is_none() {
        Some(state.app.snapshot_permit(principal).await?)
    } else {
        None
    };
    let mut gap = false;
    let mut data = match state
        .app
        .call(principal, dialect.changes(after, filter.clone()))
        .await
    {
        Err(error) if error.code == "history_gap" => {
            if !dialect.is_zha() {
                return subscribe_frozen(state, principal, socket, id, filter, true).await;
            }
            gap = true;
            lease = Some(state.app.snapshot_permit(principal).await?);
            state
                .app
                .call(principal, dialect.changes(None, filter.clone()))
                .await?
        }
        result => result?,
    };
    let at: Cursor =
        serde_json::from_value(data["at"].clone()).map_err(|_| ApiError::unavailable())?;
    let sid = Uuid::new_v4();
    if !send(
        socket,
        json!({"jsonrpc":"2.0","id":id,"result":{"subscription_id":sid,"mode":data["mode"]}}),
    )
    .await
    {
        return Err(ApiError::unavailable());
    }
    // The request has its response now: a later failure ends this subscription with a gap
    // notice instead of a second response.
    let delivered = async {
        if gap && !send(socket,json!({"jsonrpc":"2.0","method":dialect.event("gap"),"params":{"subscription_id":sid,"reason":"history_unavailable"}})).await {
            return Err(GAP_HISTORY);
        }
        if data["mode"] == "snapshot" {
            let sent = tokio::time::timeout(
                Duration::from_secs(10),
                send_snapshot(socket, sid, data, dialect),
            )
            .await
            .unwrap_or(false);
            return if sent { Ok(at) } else { Err(GAP_SNAPSHOT) };
        }
        loop {
            if let Some(changes) = data["changes"].as_array() {
                for c in changes {
                    if !send(socket,json!({"jsonrpc":"2.0","method":dialect.event("change"),"params":{"subscription_id":sid,"change":c}})).await {
                        return Err(GAP_HISTORY);
                    }
                }
            }
            let at: Cursor =
                serde_json::from_value(data["at"].clone()).map_err(|_| GAP_HISTORY)?;
            if data["more"] != true {
                return Ok(at);
            }
            data = state
                .app
                .call(principal, dialect.changes(Some(at), filter.clone()))
                .await
                .map_err(|error| gap_reason(&error))?;
        }
    }
    .await;
    drop(lease);
    match delivered {
        Ok(at) => {
            if dialect.is_zha() && !send(socket,json!({"jsonrpc":"2.0","method":"zha.checkpoint","params":{"subscription_id":sid,"at":at}})).await {
                return Ok(None);
            }
            Ok(Some((sid, at, filter)))
        }
        Err(reason) => {
            let _ = send(socket,json!({"jsonrpc":"2.0","method":dialect.event("gap"),"params":{"subscription_id":sid,"reason":reason}})).await;
            Ok(None)
        }
    }
}
const GAP_HISTORY: &str = "history_unavailable";
const GAP_SNAPSHOT: &str = "snapshot_limit";
/// Why a subscription's delivery stopped: its principal lost access, or the history it needed
/// is no longer retained.
fn gap_reason(error: &ApiError) -> &'static str {
    if matches!(error.code.as_str(), "unauthenticated" | "permission_denied") {
        "access_revoked"
    } else {
        GAP_HISTORY
    }
}
/// A started subscription, or `None` when it ended with a gap after its receipt was sent.
type Started = Option<(Uuid, Cursor, crate::stream_filter::Filter)>;
/// A subscription without a snapshot: it replays from `after` when the shared ring still holds
/// that history, otherwise it starts at the current cursor, after a `stream.gap` notice when
/// `after` could not be replayed. It never holds one of the process-wide snapshot slots.
async fn subscribe_live(
    state: &ApiState,
    principal: &str,
    socket: &mut WebSocket,
    id: &Value,
    filter: crate::stream_filter::Filter,
    after: Option<Cursor>,
) -> ApiResult<Started> {
    let requested = after.is_some();
    let replay = match after {
        Some(after) => match state
            .app
            .call(
                principal,
                Action::FilteredChanges {
                    after: Some(after),
                    filter: filter.clone(),
                },
            )
            .await
        {
            Ok(data) => Some(data),
            Err(error) if error.code == "history_gap" => None,
            Err(error) => return Err(error),
        },
        None => None,
    };
    let sid = Uuid::new_v4();
    let Some(mut data) = replay else {
        let live = state
            .app
            .call(principal, Action::StreamCursor(filter.clone()))
            .await?;
        let at: Cursor =
            serde_json::from_value(live["at"].clone()).map_err(|_| ApiError::unavailable())?;
        if !send(
            socket,
            json!({"jsonrpc":"2.0","id":id,"result":{"subscription_id":sid,"mode":"live","at":at}}),
        )
        .await
        {
            return Err(ApiError::unavailable());
        }
        if requested && !send(socket,json!({"jsonrpc":"2.0","method":"stream.gap","params":{"subscription_id":sid,"reason":GAP_HISTORY}})).await {
            return Ok(None);
        }
        return Ok(Some((sid, at, filter)));
    };
    if !send(
        socket,
        json!({"jsonrpc":"2.0","id":id,"result":{"subscription_id":sid,"mode":"replay"}}),
    )
    .await
    {
        return Err(ApiError::unavailable());
    }
    let replayed = async {
        loop {
            if let Some(changes) = data["changes"].as_array() {
                for c in changes {
                    if !send(socket,json!({"jsonrpc":"2.0","method":"stream.change","params":{"subscription_id":sid,"change":c}})).await {
                        return Err(GAP_HISTORY);
                    }
                }
            }
            let at: Cursor =
                serde_json::from_value(data["at"].clone()).map_err(|_| GAP_HISTORY)?;
            if data["more"] != true {
                return Ok(at);
            }
            data = state
                .app
                .call(
                    principal,
                    Action::FilteredChanges {
                        after: Some(at),
                        filter: filter.clone(),
                    },
                )
                .await
                .map_err(|error| gap_reason(&error))?;
        }
    }
    .await;
    match replayed {
        Ok(at) => Ok(Some((sid, at, filter))),
        Err(reason) => {
            let _ = send(socket,json!({"jsonrpc":"2.0","method":"stream.gap","params":{"subscription_id":sid,"reason":reason}})).await;
            Ok(None)
        }
    }
}
async fn subscribe_frozen(
    state: &ApiState,
    principal: &str,
    socket: &mut WebSocket,
    id: &Value,
    filter: crate::stream_filter::Filter,
    gap: bool,
) -> ApiResult<Started> {
    let frozen = state
        .app
        .freeze_stream_snapshot(principal, filter.clone())
        .await?;
    let sid = Uuid::new_v4();
    let at = frozen.at.clone();
    if !send(
        socket,
        json!({"jsonrpc":"2.0","id":id,"result":{"subscription_id":sid,"mode":"snapshot"}}),
    )
    .await
    {
        return Err(ApiError::unavailable());
    }
    if gap && !send(socket,json!({"jsonrpc":"2.0","method":"stream.gap","params":{"subscription_id":sid,"reason":GAP_HISTORY}})).await {
        return Ok(None);
    }
    // The request has its response: a snapshot that cannot be delivered within its ten-second
    // budget, or whose principal loses access, ends with a gap notice.
    let delivered = tokio::time::timeout(Duration::from_secs(10),async {
        if !send(socket,json!({"jsonrpc":"2.0","method":"stream.snapshot.begin","params":{"subscription_id":sid,"at":at}})).await { return Err(GAP_SNAPSHOT); }
        // Debug builds let tests hold a delivery open, to observe the snapshot slots.
        #[cfg(debug_assertions)]
        if let Some(ms) = std::env::var("ZEESM_TEST_SNAPSHOT_HOLD_MS").ok().and_then(|v| v.parse().ok()) {
            tokio::time::sleep(Duration::from_millis(ms)).await;
        }
        for page in frozen.shared.pages.iter() {
            if let Err(error) = state.app.call(principal,Action::Authorize).await { return Err(gap_reason(&error)); }
            // The actor already serialized this bounded page. Frame it without
            // expanding it to a second JSON tree or serializing each item again.
            let Ok(body) = std::str::from_utf8(&page.bytes) else { return Err(GAP_SNAPSHOT); };
            let text = format!("{{\"jsonrpc\":\"2.0\",\"method\":\"stream.snapshot.page\",\"params\":{{\"subscription_id\":\"{sid}\",\"data\":{body}}}}}");
            if !send_text(socket,text).await { return Err(GAP_SNAPSHOT); }
        }
        if send(socket,json!({"jsonrpc":"2.0","method":"stream.snapshot.end","params":{"subscription_id":sid,"at":at}})).await { Ok(()) } else { Err(GAP_SNAPSHOT) }
    }).await.unwrap_or(Err(GAP_SNAPSHOT));
    if let Err(reason) = delivered {
        let _ = send(socket,json!({"jsonrpc":"2.0","method":"stream.gap","params":{"subscription_id":sid,"reason":reason}})).await;
        return Ok(None);
    }
    Ok(Some((sid, at, filter)))
}
async fn replay_changes(
    state: &ApiState,
    principal: &str,
    socket: &mut WebSocket,
    sid: Uuid,
    mut at: Cursor,
    filter: &crate::stream_filter::Filter,
    dialect: Dialect,
) -> ApiResult<Cursor> {
    loop {
        let data = state
            .app
            .call(principal, dialect.changes(Some(at), filter.clone()))
            .await?;
        if let Some(changes) = data["changes"].as_array() {
            for c in changes {
                if !send(socket,json!({"jsonrpc":"2.0","method":dialect.event("change"),"params":{"subscription_id":sid,"change":c}})).await{return Err(ApiError::unavailable());}
            }
        }
        at = serde_json::from_value(data["at"].clone()).map_err(|_| ApiError::unavailable())?;
        if data["more"] != true {
            if dialect.is_zha() && !send(socket,json!({"jsonrpc":"2.0","method":"zha.checkpoint","params":{"subscription_id":sid,"at":at}})).await {return Err(ApiError::unavailable());}
            return Ok(at);
        }
    }
}
fn snapshot_page(at: &Value) -> Value {
    json!({"mode":"snapshot","at":at,"resources":[],"networks":[],"groups":[],"bindings":[],"scenes":[],"state":{}})
}
async fn send_snapshot(
    socket: &mut WebSocket,
    sid: Uuid,
    mut data: Value,
    dialect: Dialect,
) -> bool {
    let at = data["at"].clone();
    if !send(socket,json!({"jsonrpc":"2.0","method":dialect.event("snapshot.begin"),"params":{"subscription_id":sid,"at":at}})).await{return false;}
    let mut page = snapshot_page(&at);
    let mut bytes = 1024usize;
    for collection in ["networks", "resources", "groups", "bindings", "scenes"] {
        if let Value::Array(values) = data[collection].take() {
            for value in values {
                let size = serde_json::to_vec(&value).map_or(usize::MAX, |v| v.len() + 1);
                if size > 240 * 1024 {
                    return false;
                }
                if bytes + size > 240 * 1024 {
                    if !send(socket,json!({"jsonrpc":"2.0","method":dialect.event("snapshot.page"),"params":{"subscription_id":sid,"data":page}})).await{return false;}
                    page = snapshot_page(&at);
                    bytes = 1024;
                }
                page[collection].as_array_mut().unwrap().push(value);
                bytes += size;
            }
        }
    }
    if let Value::Object(values) = data["state"].take() {
        for (key, value) in values {
            let size = serde_json::to_vec(&value).map_or(usize::MAX, |v| v.len() + key.len() + 8);
            if size > 240 * 1024 {
                return false;
            }
            if bytes + size > 240 * 1024 {
                if !send(socket,json!({"jsonrpc":"2.0","method":dialect.event("snapshot.page"),"params":{"subscription_id":sid,"data":page}})).await{return false;}
                page = snapshot_page(&at);
                bytes = 1024;
            }
            page["state"].as_object_mut().unwrap().insert(key, value);
            bytes += size;
        }
    }
    if !send(socket,json!({"jsonrpc":"2.0","method":dialect.event("snapshot.page"),"params":{"subscription_id":sid,"data":page}})).await{return false;}
    send(socket,json!({"jsonrpc":"2.0","method":dialect.event("snapshot.end"),"params":{"subscription_id":sid,"at":at}})).await
}
#[cfg(test)]
mod embedding_tests {
    use super::{HeaderMap, frame_ancestors};
    use crate::config::Embedding;
    fn sources(embedding: Embedding, host: Option<&str>) -> String {
        let mut headers = HeaderMap::new();
        if let Some(host) = host {
            headers.insert("host", host.parse().unwrap());
        }
        frame_ancestors(embedding, &headers)
    }
    #[test]
    fn no_page_may_frame_the_ui_unless_embedding_is_turned_on() {
        for host in [None, Some("192.0.2.10:8787"), Some("hub.example")] {
            assert_eq!(sources(Embedding::None, host), "'none'");
        }
    }
    #[test]
    fn same_host_names_the_requested_host_on_any_port() {
        assert_eq!(
            sources(Embedding::SameHost, Some("192.0.2.10:28787")),
            "'self' http://192.0.2.10:* https://192.0.2.10:*"
        );
        assert_eq!(
            sources(Embedding::SameHost, Some("hub.example")),
            "'self' http://hub.example:* https://hub.example:*"
        );
    }
    #[test]
    fn a_host_that_is_not_a_source_allows_no_page() {
        for host in [
            None,
            Some("[::1]:8787"),
            Some("[2001:db8::1]"),
            Some("hub.example."),
            Some(""),
            Some(":8787"),
            Some("hub.example *"),
            Some("hub.example;script-src"),
            Some("*.example"),
        ] {
            assert_eq!(sources(Embedding::SameHost, host), "'none'", "{host:?}");
        }
    }
}
#[cfg(test)]
mod session_cookie_tests {
    use super::session_cookie;
    #[test]
    fn the_cookie_is_secure_unless_the_gateway_serves_plain_http() {
        assert_eq!(
            session_cookie("abc", false),
            "zeesm_session=abc; Path=/; HttpOnly; Secure; SameSite=Strict; Max-Age=28800"
        );
        assert_eq!(
            session_cookie("abc", true),
            "zeesm_session=abc; Path=/; HttpOnly; SameSite=Strict; Max-Age=28800"
        );
    }
}
