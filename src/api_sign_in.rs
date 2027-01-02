//! Administrator browser sign-in: one-time setup code, then a password.
//!
//! These routes are reachable without a session. They share the
//! authentication-failure budget and run one password derivation at a time.
use super::*;
use crate::browser_password::{self as password, Record};
use axum::extract::Request;
use std::net::IpAddr;

#[derive(Clone, Copy)]
struct Source(IpAddr);
/// A visit from a local-network address that names the gateway by address or `localhost`:
/// the only visits whose first choice needs no setup code.
#[derive(Clone, Copy)]
struct LocalVisit(bool);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Setup {
    /// Optional for the first choice from a local-network address.
    #[serde(default)]
    setup_code: Option<String>,
    #[serde(default)]
    password: Option<String>,
    /// Owner's choice: browser sessions without a password.
    #[serde(default)]
    open_access: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignIn {
    password: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Change {
    #[serde(default)]
    current_password: Option<String>,
    #[serde(default)]
    new_password: Option<String>,
    #[serde(default)]
    open_access: bool,
}

pub(super) fn router(state: ApiState) -> Router<ApiState> {
    Router::new()
        .route("/v1/session/setup", get(status).post(setup))
        .route("/v1/session/password", post(sign_in))
        .route("/v1/session/open", post(open))
        .layer(DefaultBodyLimit::max(4 * 1024))
        .route_layer(middleware::from_fn(json_input_limit))
        .route_layer(middleware::from_fn_with_state(state, public))
}
/// Admission for unauthenticated sign-in routes.
async fn public(State(state): State<ApiState>, mut request: Request, next: Next) -> Response {
    let Ok(_permit) = state.requests.clone().try_acquire_owned() else {
        return ApiError::new(429, "resource_limit", "too many concurrent requests")
            .into_response();
    };
    // The protected Unix socket is for local administration, not browser sign-in.
    if request
        .extensions()
        .get::<crate::server::PeerUid>()
        .is_some()
    {
        return ApiError::new(404, "not_found", "API route not found").into_response();
    }
    if !same_origin(request.headers()) {
        return ApiError::new(403, "origin_denied", "cross-origin request denied").into_response();
    }
    let source = request
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|c| c.0.ip())
        .unwrap_or(IpAddr::from([127, 0, 0, 1]));
    if request.method() == "GET" && !state.limits.lock().unwrap().session_probe() {
        return rate_limit().into_response();
    }
    let local = password::local_source(source)
        && request
            .headers()
            .get("host")
            .and_then(|v| v.to_str().ok())
            .is_some_and(password::address_host);
    request.extensions_mut().insert(Source(source));
    request.extensions_mut().insert(LocalVisit(local));
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert("cache-control", "no-store".parse().unwrap());
    response
}
fn exhausted(state: &ApiState, source: IpAddr) -> ApiResult<()> {
    if state.limits.lock().unwrap().failures_exhausted(source) {
        return Err(rate_limit());
    }
    Ok(())
}
fn failed(state: &ApiState, source: IpAddr, error: ApiError) -> ApiError {
    if state.limits.lock().unwrap().failure(source) {
        error
    } else {
        rate_limit()
    }
}
/// Run one blocking derivation; waiting callers give up rather than queue indefinitely.
async fn derivation<T: Send + 'static>(
    state: &ApiState,
    source: IpAddr,
    work: impl FnOnce() -> T + Send + 'static,
) -> ApiResult<T> {
    let _permit = tokio::time::timeout(
        Duration::from_secs(10),
        state.password_work.clone().acquire_owned(),
    )
    .await
    .map_err(|_| ApiError::new(429, "resource_limit", "sign-in is busy; retry shortly"))?
    .map_err(|_| ApiError::unavailable())?;
    // Failures recorded while this request waited still apply.
    exhausted(state, source)?;
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| ApiError::unavailable())
}
fn invalid_password() -> ApiError {
    ApiError::new(401, "unauthenticated", "invalid password")
}
fn weak_password() -> ApiError {
    ApiError::invalid(format!(
        "password must contain {} to {} characters",
        password::MIN_CHARS,
        password::MAX_CHARS
    ))
}
async fn status(
    State(s): State<ApiState>,
    Extension(LocalVisit(local)): Extension<LocalVisit>,
) -> ApiResult<Json<Value>> {
    let mut value = s.app.call("", Action::SignInStatus).await?;
    let first = value["password_set"] == false && value["open_access"] == false;
    value["setup_code_required"] = json!(!(first && local));
    Ok(Json(value))
}
/// Verify the stored password and return the authority it grants.
async fn verify(
    s: &ApiState,
    source: IpAddr,
    candidate: String,
) -> ApiResult<crate::credentials::Authority> {
    exhausted(s, source)?;
    let verifier = match s.app.call("", Action::PasswordVerifier).await {
        Ok(value) => value,
        Err(error) if error.status == 401 => return Err(failed(s, source, invalid_password())),
        Err(error) => return Err(error),
    };
    let record: Record =
        serde_json::from_value(verifier["record"].clone()).map_err(|_| ApiError::unavailable())?;
    let epoch = verifier["epoch"]
        .as_u64()
        .ok_or_else(ApiError::unavailable)?;
    let generation = record.generation;
    if !derivation(s, source, move || record.verify(&candidate)).await? {
        return Err(failed(s, source, invalid_password()));
    }
    Ok(crate::credentials::Authority {
        generation,
        epoch,
        password: true,
    })
}
/// Open a session for administrator authority, checked again by the actor.
async fn admin_session(
    s: &ApiState,
    authority: crate::credentials::Authority,
) -> ApiResult<Response> {
    let access = s
        .app
        .clone()
        .with_credential("admin".into(), Some(authority))
        .call("admin", Action::Access)
        .await?;
    open_session(s, Principal("admin".into(), Some(authority)), &access)
}
async fn commit(
    s: &ApiState,
    proof: password::Proof,
    record: Record,
) -> ApiResult<crate::credentials::Authority> {
    let committed = s
        .app
        .call(
            "",
            Action::CommitPassword {
                proof,
                record: Box::new(record),
            },
        )
        .await?;
    Ok(crate::credentials::Authority {
        generation: committed["generation"]
            .as_u64()
            .ok_or_else(ApiError::unavailable)?,
        epoch: committed["epoch"]
            .as_u64()
            .ok_or_else(ApiError::unavailable)?,
        password: true,
    })
}
async fn setup(
    State(s): State<ApiState>,
    Extension(Source(source)): Extension<Source>,
    Extension(LocalVisit(local)): Extension<LocalVisit>,
    Json(request): Json<Setup>,
) -> ApiResult<Response> {
    exhausted(&s, source)?;
    let invalid_code = || ApiError::new(401, "unauthenticated", "invalid or expired setup code");
    let (proof, generation) = match request.setup_code.filter(|c| !c.trim().is_empty()) {
        Some(code) => {
            if code.len() > 64 {
                return Err(failed(&s, source, invalid_code()));
            }
            let code = password::hash(&code);
            let checked = match s.app.call("", Action::CheckSetupCode(code)).await {
                Ok(value) => value,
                Err(error) if error.status == 401 => return Err(failed(&s, source, error)),
                Err(error) => return Err(error),
            };
            let generation = checked["generation"]
                .as_u64()
                .ok_or_else(ApiError::unavailable)?;
            (password::Proof::Code(code), generation)
        }
        // The first choice needs no code from the local network; the actor
        // admits it only while no password or open-access choice exists.
        None if local => (password::Proof::FirstLocal, 0),
        None => return Err(failed(&s, source, invalid_code())),
    };
    validate_choice(request.password.as_deref(), request.open_access)?;
    let generation = generation
        .checked_add(1)
        .ok_or_else(ApiError::unavailable)?;
    let record = new_record(&s, source, request.password, generation).await?;
    let authority = match commit(&s, proof, record).await {
        Err(error) if error.status == 401 => return Err(failed(&s, source, error)),
        other => other?,
    };
    admin_session(&s, authority).await
}
async fn sign_in(
    State(s): State<ApiState>,
    Extension(Source(source)): Extension<Source>,
    Json(request): Json<SignIn>,
) -> ApiResult<Response> {
    if request.password.len() > 512 {
        return Err(failed(&s, source, invalid_password()));
    }
    let authority = verify(&s, source, request.password).await?;
    admin_session(&s, authority).await
}
pub(super) async fn change_password(
    Extension(s): Extension<ApiState>,
    Extension(caller): Extension<Principal>,
    connection: Option<Extension<axum::extract::ConnectInfo<std::net::SocketAddr>>>,
    headers: HeaderMap,
    Json(request): Json<Change>,
) -> ApiResult<Response> {
    if caller.0 != "admin" {
        return Err(ApiError::new(
            403,
            "permission_denied",
            "administrator authority required",
        ));
    }
    let source = connection.map_or(IpAddr::from([127, 0, 0, 1]), |c| c.0.0.ip());
    // The request is bound to the caller's credential; password state is read
    // and committed through unbound calls, then checked again for the new session.
    let mut s = s;
    s.app = s.app.with_credential(String::new(), None);
    validate_choice(request.new_password.as_deref(), request.open_access)?;
    // In open access the authenticated administrator needs no current password.
    let current = match s.app.call("", Action::OpenAccess).await {
        Ok(value) => value["generation"]
            .as_u64()
            .ok_or_else(ApiError::unavailable)?,
        Err(error) if error.status == 401 => {
            let candidate = request.current_password.unwrap_or_default();
            if candidate.len() > 512 {
                return Err(failed(&s, source, invalid_password()));
            }
            verify(&s, source, candidate).await?.generation
        }
        Err(error) => return Err(error),
    };
    let generation = current.checked_add(1).ok_or_else(ApiError::unavailable)?;
    let record = new_record(&s, source, request.new_password, generation).await?;
    let authority = commit(&s, password::Proof::Current, record).await?;
    // Other password sessions lose access at their next request; this one is replaced.
    if let Some(hash) = session_hash(&headers) {
        s.sessions.lock().unwrap().remove(&hash);
    }
    admin_session(&s, authority).await
}
/// Exactly one of a new password or open access.
fn validate_choice(password: Option<&str>, open_access: bool) -> ApiResult<()> {
    match (password, open_access) {
        (None, true) => Ok(()),
        (Some(candidate), false) if password::acceptable(candidate) => Ok(()),
        (Some(_), false) => Err(weak_password()),
        _ => Err(ApiError::invalid(
            "choose either a new password or open access",
        )),
    }
}
async fn new_record(
    s: &ApiState,
    source: IpAddr,
    candidate: Option<String>,
    generation: u64,
) -> ApiResult<Record> {
    match candidate {
        Some(candidate) => {
            derivation(s, source, move || Record::derive(&candidate, generation)).await
        }
        None => Ok(Record::open(generation)),
    }
}
/// The owner chose open access; this opens an administrator session without a password.
async fn open(State(s): State<ApiState>) -> ApiResult<Response> {
    let value = s.app.call("", Action::OpenAccess).await?;
    let authority = crate::credentials::Authority {
        generation: value["generation"]
            .as_u64()
            .ok_or_else(ApiError::unavailable)?,
        epoch: value["epoch"].as_u64().ok_or_else(ApiError::unavailable)?,
        password: true,
    };
    admin_session(&s, authority).await
}
pub(super) async fn issue_setup_code(
    Extension(s): Extension<ApiState>,
    Extension(caller): Extension<Principal>,
    peer: Option<Extension<crate::server::PeerUid>>,
) -> ApiResult<Json<Value>> {
    if !peer.is_some_and(|Extension(peer)| peer.0 == 0 || peer.0 == s.administrator_uid) {
        return Err(ApiError::new(
            403,
            "permission_denied",
            "setup codes require the local administrator UID",
        ));
    }
    Ok(Json(s.app.call(&caller.0, Action::IssueSetupCode).await?))
}
