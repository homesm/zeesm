//! Binary streaming uses its own bounds after the ordinary authentication layer.
use super::*;
use crate::artifacts::{self, CHUNK, Kind, Metadata, Request as ArtifactRequest, TRANSFER_SECONDS};
use chrono::Utc;

fn malformed(message: &str) -> ApiError {
    ApiError::new(400, "invalid_request", message)
}
fn header<'a>(headers: &'a HeaderMap, name: &str) -> ApiResult<&'a str> {
    if headers.get_all(name).iter().count() != 1 {
        return Err(malformed("artifact headers must occur exactly once"));
    }
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| malformed("invalid artifact header"))
}
async fn access(
    s: &ApiState,
    p: &Principal,
    kind: Kind,
    download: bool,
    id: Option<Uuid>,
) -> ApiResult<bool> {
    let value = s
        .app
        .call(&p.0, Action::ArtifactAccess { kind, download, id })
        .await?;
    Ok(value["administrator"] == true)
}
/// The owner of an artifact an administrator stages for an enrolled MCP subject: MCP carries
/// no files and its tokens do not authenticate this API, so the subject cannot upload one.
#[cfg(feature = "mcp")]
async fn recipient(
    s: &ApiState,
    administrator: bool,
    kind: Kind,
    subject: &str,
) -> ApiResult<String> {
    if !administrator {
        return Err(ApiError::new(
            403,
            "permission_denied",
            "only an administrator can stage an artifact for an MCP subject",
        ));
    }
    let config = s.app.configuration().await?;
    let grant = config
        .mcp
        .principals
        .iter()
        .filter(|_| config.mcp.enabled)
        .find(|grant| grant.subject == subject)
        .ok_or_else(|| ApiError::invalid("the named MCP subject is not enrolled"))?;
    if !grant.scopes.iter().any(|scope| scope == kind.scope()) {
        return Err(ApiError::invalid(format!(
            "the named MCP subject lacks {}",
            kind.scope()
        )));
    }
    Ok(config.mcp.principal(subject))
}
#[cfg(not(feature = "mcp"))]
async fn recipient(_: &ApiState, _: bool, _: Kind, _: &str) -> ApiResult<String> {
    Err(ApiError::invalid("MCP is not included in this build"))
}
pub(super) async fn upload(
    Extension(s): Extension<ApiState>,
    Extension(p): Extension<Principal>,
    request: axum::extract::Request,
) -> ApiResult<Response> {
    let h = request.headers();
    if header(h, "content-type")? != "application/octet-stream"
        || h.contains_key("content-encoding")
    {
        return Err(malformed(
            "artifacts require unencoded application/octet-stream",
        ));
    }
    let kind = Kind::parse(header(h, "x-zeesm-artifact-kind")?)
        .filter(|k| *k != Kind::BackupExport)
        .ok_or_else(|| ApiError::invalid("artifact kind must be ota, profile or backup_import"))?;
    let administrator = access(&s, &p, kind, false, None).await?;
    let owner = if h.contains_key("x-zeesm-artifact-for") {
        recipient(&s, administrator, kind, header(h, "x-zeesm-artifact-for")?).await?
    } else {
        p.0.clone()
    };
    let length = header(h, "x-zeesm-artifact-length")?;
    if length.len() > 20 || !length.bytes().all(|b| b.is_ascii_digit()) {
        return Err(malformed("invalid artifact length"));
    }
    let length: u64 = length
        .parse()
        .map_err(|_| malformed("invalid artifact length"))?;
    if length == 0 || length > kind.max_bytes() {
        return Err(ApiError::new(
            413,
            "artifact_too_large",
            "artifact length exceeds its kind's bounds",
        ));
    }
    if h.contains_key("content-length")
        && header(h, "content-length")?.parse::<u64>().ok() != Some(length)
    {
        return Err(malformed(
            "content length differs from declared artifact length",
        ));
    }
    let sha256 = header(h, "x-zeesm-artifact-sha256")?;
    if sha256.len() != 64
        || !sha256
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(malformed(
            "artifact SHA-256 must be 64 lowercase hexadecimal characters",
        ));
    }
    let now = Utc::now().timestamp();
    let metadata = Metadata {
        artifact_id: Uuid::new_v4(),
        kind,
        length,
        sha256: sha256.into(),
        created_at: now,
        expires_at: now + TRANSFER_SECONDS as i64,
        principal: owner,
        ready: false,
    };
    let service = &s.app.artifacts;
    let _slot = service.lease(metadata.artifact_id)?;
    // Input transport retains at most 256 KiB; the file worker uses at most 64
    // KiB. Reserve both for the transfer, not the declared artifact length.
    let _buffers = s
        .app
        .outbound_bytes
        .clone()
        .try_acquire_many_owned((256 * 1024 + CHUNK) as u32)
        .map_err(|_| ApiError::new(429, "resource_limit", "artifact buffers exhausted"))?;
    service.cleanup().await?;
    service
        .store
        .artifact(ArtifactRequest::Reserve(metadata.clone()))
        .await?;
    let resources = Arc::new(UploadResources {
        _slot,
        _buffers,
        _cleanup: artifacts::UploadGuard {
            id: metadata.artifact_id,
            store: service.store.clone(),
        },
    });
    artifacts::directory(&service.directory).await?;
    let file = artifacts::File::open(
        service.path(metadata.artifact_id),
        true,
        length,
        resources.clone(),
    )
    .await?;
    let mut body = request.into_body().into_data_stream();
    let mut received = 0u64;
    let mut hash = Sha256::new();
    while let Some(data) = tokio::time::timeout(Duration::from_secs(10), body.next())
        .await
        .map_err(|_| ApiError::new(408, "request_timeout", "artifact upload stalled"))?
    {
        let data = data.map_err(|_| malformed("artifact upload is incomplete"))?;
        if data.len() > 256 * 1024 || received.saturating_add(data.len() as u64) > length {
            return Err(ApiError::new(
                413,
                "artifact_too_large",
                "artifact stream exceeds declared bounds",
            ));
        }
        for chunk in data.chunks(CHUNK) {
            access(&s, &p, kind, false, None).await?;
            file.write(chunk).await?;
            hash.update(chunk);
            received += chunk.len() as u64;
        }
    }
    if received != length || hex::encode(hash.finalize()) != metadata.sha256 {
        return Err(ApiError::new(
            422,
            "artifact_integrity",
            "artifact length or SHA-256 does not match",
        ));
    }
    file.sync().await?;
    drop(file);
    artifacts::sync_directory(service.directory.clone()).await?;
    access(&s, &p, kind, false, None).await?;
    let complete = service
        .store
        .artifact(ArtifactRequest::Complete(metadata.artifact_id))
        .await?
        .ok_or_else(ApiError::unavailable)?;
    Ok((StatusCode::CREATED, Json(complete.public())).into_response())
}

struct UploadResources {
    _slot: artifacts::Lease,
    _buffers: tokio::sync::OwnedSemaphorePermit,
    _cleanup: artifacts::UploadGuard,
}
struct DownloadResources {
    _slot: artifacts::Lease,
    _metadata: tokio::sync::OwnedSemaphorePermit,
    _deadline: Option<crate::server::TransferGuard>,
}
struct Download {
    file: artifacts::File,
    metadata: Metadata,
    remaining: u64,
    hash: Sha256,
    state: ApiState,
    principal: Principal,
    deadline: tokio::time::Instant,
}
pub(super) async fn download(
    Extension(s): Extension<ApiState>,
    Extension(p): Extension<Principal>,
    Path(id): Path<Uuid>,
    deadlines: Option<Extension<crate::server::TransferDeadlines>>,
) -> ApiResult<Response> {
    let service = &s.app.artifacts;
    let slot = service.lease(id)?;
    let metadata = service
        .store
        .artifact(ArtifactRequest::Get(id))
        .await?
        .filter(|m| m.ready)
        .ok_or_else(|| ApiError::new(404, "not_found", "artifact not found"))?;
    let admin = access(&s, &p, metadata.kind, true, Some(id)).await?;
    if !admin && metadata.principal != p.0 {
        return Err(ApiError::new(404, "not_found", "artifact not found"));
    }
    if metadata.kind == Kind::BackupImport {
        return Err(ApiError::new(
            403,
            "permission_denied",
            "backup imports are not downloadable exports",
        ));
    }
    if metadata.expires_at <= Utc::now().timestamp() {
        return Err(ApiError::new(410, "artifact_expired", "artifact expired"));
    }
    let buffer = s
        .app
        .outbound_bytes
        .clone()
        .try_acquire_many_owned(4096)
        .map_err(|_| ApiError::new(429, "resource_limit", "artifact buffers exhausted"))?;
    // Validate the directory without creating or changing anything on a read.
    let directory = tokio::fs::symlink_metadata(&service.directory)
        .await
        .map_err(|_| ApiError::unavailable())?;
    if !directory.is_dir() || directory.file_type().is_symlink() {
        return Err(ApiError::unavailable());
    }
    let length = metadata.length;
    let sha256 = metadata.sha256.clone();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(TRANSFER_SECONDS);
    let guard = deadlines.map(|Extension(deadlines)| deadlines.arm(Uuid::new_v4(), deadline));
    let resources = Arc::new(DownloadResources {
        _slot: slot,
        _metadata: buffer,
        _deadline: guard,
    });
    let file = artifacts::File::open(service.path(id), false, length, resources).await?;
    let download = Download {
        file,
        remaining: length,
        metadata,
        hash: Sha256::new(),
        state: s,
        principal: p,
        deadline,
    };
    let stream = futures_util::stream::try_unfold(download, |mut download| async move {
        if download.remaining == 0 {
            return Ok::<_, std::io::Error>(None);
        }
        let chunk = tokio::time::timeout_at(download.deadline, async {
            let fail = || std::io::Error::other("artifact transfer unavailable");
            access(
                &download.state,
                &download.principal,
                download.metadata.kind,
                true,
                Some(download.metadata.artifact_id),
            )
            .await
            .map_err(|_| fail())?;
            if download.metadata.expires_at <= Utc::now().timestamp() {
                return Err(fail());
            }
            let size = download.remaining.min(CHUNK as u64) as usize;
            let permit = download
                .state
                .app
                .outbound_bytes
                .clone()
                .try_acquire_many_owned(size as u32)
                .map_err(|_| fail())?;
            let bytes = download.file.read(size, permit).await.map_err(|_| fail())?;
            download.hash.update(&bytes);
            download.remaining -= size as u64;
            if download.remaining == 0
                && hex::encode(download.hash.clone().finalize()) != download.metadata.sha256
            {
                return Err(fail());
            }
            Ok(bytes)
        })
        .await
        .map_err(|_| std::io::Error::other("artifact download deadline elapsed"))??;
        Ok(Some((chunk, download)))
    });
    let mut response = axum::body::Body::from_stream(stream).into_response();
    response
        .headers_mut()
        .insert("content-type", "application/octet-stream".parse().unwrap());
    response
        .headers_mut()
        .insert("content-length", length.to_string().parse().unwrap());
    response.headers_mut().insert(
        "content-disposition",
        format!("attachment; filename=\"{id}.bin\"")
            .parse()
            .unwrap(),
    );
    response
        .headers_mut()
        .insert("x-zeesm-artifact-sha256", sha256.parse().unwrap());
    Ok(response)
}
