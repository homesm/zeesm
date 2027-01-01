//! The gateway's own updates, for administrators only. Automation clients reach neither these
//! routes nor an MCP tool for them: an install ends with a restart of the gateway.
use super::*;
use crate::update::Updates;
use homesm_lists::ChannelName;

/// The routes, when this process serves a gateway that looks after its own updates.
pub(super) fn routes(router: Router<ApiState>, state: &ApiState) -> Router<ApiState> {
    let Some(updates) = state.updates.clone() else {
        return router;
    };
    router.merge(
        Router::new()
            .route("/v1/update", get(view).patch(choose))
            .route("/v1/update/check", post(check))
            .route("/v1/update/install", post(install))
            .route_layer(middleware::from_fn(administrator))
            .layer(Extension(updates)),
    )
}
async fn administrator(
    Extension(caller): Extension<Principal>,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    if caller.0 != "admin" {
        return ApiError::new(403, "permission_denied", "administrator authority required")
            .into_response();
    }
    next.run(request).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    channel: Option<ChannelName>,
    automatic_checks: Option<bool>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Install {
    version: String,
    build: String,
}
async fn view(Extension(updates): Extension<Arc<Updates>>) -> Json<Value> {
    Json(updates.view())
}
/// Read the channel's file, unless that was done within the last minute.
async fn check(Extension(updates): Extension<Arc<Updates>>) -> Json<Value> {
    updates.look().await;
    Json(updates.view())
}
async fn choose(
    Extension(updates): Extension<Arc<Updates>>,
    Json(choice): Json<Choice>,
) -> ApiResult<Json<Value>> {
    updates
        .choose(choice.channel, choice.automatic_checks)
        .await?;
    Ok(Json(updates.view()))
}
async fn install(
    Extension(updates): Extension<Arc<Updates>>,
    Json(install): Json<Install>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    updates.install(&install.version, &install.build)?;
    Ok((StatusCode::ACCEPTED, Json(updates.view())))
}
