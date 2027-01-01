//! Device support recordings and local profiles over HTTP: the recording, its draft
//! profile, the support file download, and local profile listing and validation.
use super::*;

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct After {
    after: Option<u64>,
}
pub(super) async fn recording(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    Query(q): Query<After>,
) -> ApiResult<Json<Value>> {
    view(
        &s,
        &principal.0,
        "support",
        id,
        q.after.map(|a| a.to_string()),
    )
    .await
}
pub(super) async fn draft(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    view(&s, &principal.0, "support-draft", id, None).await
}
/// The support file as a JSON attachment named after the model and the UTC date.
pub(super) async fn bundle(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let Json(value) = view(&s, &principal.0, "support-bundle", id, None).await?;
    let text = serde_json::to_string_pretty(&value).map_err(|_| ApiError::unavailable())?;
    if text.len() > crate::support_draft::BUNDLE_BYTES {
        return Err(ApiError::new(
            413,
            "support_file_limit",
            "the support file exceeds 2 MiB",
        ));
    }
    let model =
        crate::support_draft::file_name_part(value["device"]["model"].as_str().unwrap_or("device"));
    let name = format!(
        "attachment; filename=\"zeesm-support-{model}-{}.json\"",
        chrono::Utc::now().format("%Y%m%d")
    );
    Ok((
        [
            (
                axum::http::header::CONTENT_TYPE,
                "application/json".to_owned(),
            ),
            (axum::http::header::CONTENT_DISPOSITION, name),
            (axum::http::header::CACHE_CONTROL, "no-store".to_owned()),
        ],
        text,
    )
        .into_response())
}
async fn view(
    s: &ApiState,
    principal: &str,
    name: &str,
    id: String,
    after: Option<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        s.app
            .call(
                principal,
                Action::Query {
                    collection: name.into(),
                    id: Some(id),
                    limit: 100,
                    cursor: after,
                },
            )
            .await?,
    ))
}
pub(super) async fn local_profiles(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
) -> ApiResult<Json<Value>> {
    query(
        &s,
        &principal.0,
        "local-profiles",
        None,
        PageQuery::default(),
    )
    .await
}
pub(super) async fn local_profile(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    query(
        &s,
        &principal.0,
        "local-profiles",
        Some(id),
        PageQuery::default(),
    )
    .await
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Source {
    source: String,
}
pub(super) async fn validate(
    Extension(s): Extension<ApiState>,
    Extension(principal): Extension<Principal>,
    Json(request): Json<Source>,
) -> ApiResult<Json<Value>> {
    if request.source.len() > crate::local_profiles::SOURCE_BYTES {
        return Err(ApiError::new(
            413,
            "source_limit",
            "profile source exceeds 64 KiB",
        ));
    }
    Ok(Json(
        s.app
            .call(&principal.0, Action::ValidateLocalProfile(request.source))
            .await?,
    ))
}
