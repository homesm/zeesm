use super::*;

pub(super) async fn validate(
    Extension(s): Extension<ApiState>,
    Extension(p): Extension<Principal>,
    Json(request): Json<crate::configuration::Request>,
) -> ApiResult<Response> {
    s.app.call(&p.0, Action::ConfigurationAccess).await?;
    // The form sends the JSON form of a draft; its size counts like TOML text.
    let source = match (&request.document, &request.configuration) {
        (Some(document), None) => document.len(),
        (None, Some(value)) => serde_json::to_vec(value).map_or(usize::MAX, |v| v.len()),
        _ => {
            return Err(ApiError::invalid("send either document or configuration"));
        }
    };
    if source > crate::configuration::SOURCE_BYTES {
        return Err(ApiError::new(
            413,
            "source_limit",
            "Configuration exceeds 64 KiB of UTF-8 text.",
        ));
    }
    if request.base_fingerprint.as_ref().is_some_and(|v| {
        v.len() != 64
            || !v
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }) {
        return Err(ApiError::invalid(
            "base_fingerprint must be a lowercase SHA-256 digest",
        ));
    }
    if request.base_revision.as_ref().is_some_and(|v| {
        v.len() > 19
            || v.parse::<i64>()
                .map_or(true, |n| n < 1 || n.to_string() != *v)
    }) {
        return Err(ApiError::invalid(
            "base_revision must be a positive canonical decimal revision",
        ));
    }
    // One process-wide parser job. Cancellation does not release its slot while
    // a blocking parser still owns the source and allocations. No idle task.
    let permit = parser_permit()?;
    let allocation_cost = 65536 + source * 16;
    let (document, configuration) = (request.document, request.configuration);
    let (candidate, draft) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let decoded = match (document, configuration) {
            (Some(document), _) => crate::configuration::decode(&document),
            (None, Some(value)) => crate::configuration::decode_json(value),
            (None, None) => unreachable!("checked above"),
        };
        // Only a draft that passes the parser's checks is returned in its other form,
        // so a rejected draft is never echoed back, like parser errors.
        let checked = decoded.and_then(crate::configuration::check);
        let draft = checked.as_ref().ok().and_then(crate::configuration::draft);
        (checked.map(Box::new), draft)
    })
    .await
    .map_err(|_| ApiError::unavailable())?;
    let mut value = s
        .app
        .call(
            &p.0,
            Action::ValidateConfiguration {
                candidate,
                base_fingerprint: request.base_fingerprint,
                base_revision: request.base_revision,
                allocation_cost,
            },
        )
        .await?;
    value["draft"] = draft.unwrap_or(Value::Null);
    Ok(([("cache-control", "no-store")], Json(value)).into_response())
}

/// The settings form description; the same for every request to this binary.
pub(super) async fn form(
    Extension(s): Extension<ApiState>,
    Extension(p): Extension<Principal>,
) -> ApiResult<Response> {
    s.app.call(&p.0, Action::ConfigurationAccess).await?;
    Ok((
        [("cache-control", "private, max-age=300")],
        Json(crate::configuration_form::describe()),
    )
        .into_response())
}

fn parser_permit() -> ApiResult<tokio::sync::OwnedSemaphorePermit> {
    static PARSER: std::sync::OnceLock<Arc<Semaphore>> = std::sync::OnceLock::new();
    PARSER
        .get_or_init(|| Arc::new(Semaphore::new(1)))
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError::new(429, "resource_limit", "Configuration validation is busy."))
}
pub(super) async fn network(
    Extension(s): Extension<ApiState>,
    Extension(p): Extension<Principal>,
    Json(request): Json<crate::network_configuration::Draft>,
) -> ApiResult<Response> {
    // The shared parser permit survives request cancellation. Snapshot authority
    // and the final revision check surround all off-actor parsing.
    s.app.call(&p.0, Action::ConfigurationAccess).await?;
    crate::network_configuration::revision(&request.base_revision)?;
    if request.base_fingerprint.as_ref().is_some_and(|v| {
        v.len() != 64
            || !v
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }) {
        return Err(ApiError::invalid("invalid configuration fingerprint"));
    }
    let permit = parser_permit()?;
    let Json(mut snapshot) = query(&s, &p.0, "configuration", None, PageQuery::default()).await?;
    let configuration = snapshot["configuration"].take();
    let candidate = tokio::task::spawn_blocking(move || -> ApiResult<_> {
        let _permit = permit;
        let validation = OperationRequest {
            request_id: Uuid::nil(),
            admit_before: now(),
            target: Target {
                kind: "service".into(),
                id: "daemon".into(),
            },
            action: "configuration.network.set".into(),
            arguments: serde_json::json!({"network":request.network}),
            timeout_ms: 1,
            expected_revision: Some(request.base_revision.clone()),
            confirm_within_ms: None,
        };
        crate::actions::validate(&validation)?;
        let current = serde_json::from_value(configuration).map_err(|_| ApiError::unavailable())?;
        Ok(crate::network_configuration::Prepared {
            candidate: crate::network_configuration::candidate(&current, request.network)
                .map(Box::new),
            base_revision: request.base_revision,
            base_fingerprint: request.base_fingerprint,
        })
    })
    .await
    .map_err(|_| ApiError::unavailable())??;
    let value = s
        .app
        .call(
            &p.0,
            Action::ValidateNetworkConfiguration(Box::new(candidate)),
        )
        .await?;
    Ok(([("cache-control", "no-store")], Json(value)).into_response())
}

pub(super) async fn networks(
    Extension(s): Extension<ApiState>,
    Extension(p): Extension<Principal>,
    Json(request): Json<crate::network_configuration::BatchDraft>,
) -> ApiResult<Response> {
    // The shared parser permit survives request cancellation. Snapshot authority
    // and the final revision check surround all off-actor parsing.
    s.app.call(&p.0, Action::ConfigurationAccess).await?;
    crate::network_configuration::revision(&request.base_revision)?;
    if request.base_fingerprint.as_ref().is_some_and(|v| {
        v.len() != 64
            || !v
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }) {
        return Err(ApiError::invalid("invalid configuration fingerprint"));
    }
    let permit = parser_permit()?;
    let Json(mut snapshot) = query(&s, &p.0, "configuration", None, PageQuery::default()).await?;
    let configuration = snapshot["configuration"].take();
    let candidate = tokio::task::spawn_blocking(move || -> ApiResult<_> {
        let _permit = permit;
        let validation = OperationRequest {
            request_id: Uuid::nil(),
            admit_before: now(),
            target: Target {
                kind: "service".into(),
                id: "daemon".into(),
            },
            action: "configuration.networks.set".into(),
            arguments: serde_json::json!({"settings":request.settings}),
            timeout_ms: 1,
            expected_revision: Some(request.base_revision.clone()),
            confirm_within_ms: None,
        };
        crate::actions::validate(&validation)?;
        let current = serde_json::from_value(configuration).map_err(|_| ApiError::unavailable())?;
        Ok(crate::network_configuration::Prepared {
            candidate: crate::network_configuration::batch_candidate(&current, request.settings)
                .map(Box::new),
            base_revision: request.base_revision,
            base_fingerprint: request.base_fingerprint,
        })
    })
    .await
    .map_err(|_| ApiError::unavailable())??;
    let value = s
        .app
        .call(
            &p.0,
            Action::ValidateNetworkConfiguration(Box::new(candidate)),
        )
        .await?;
    Ok(([("cache-control", "no-store")], Json(value)).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DiscoveryRequest {
    #[serde(default)]
    address: Option<String>,
}

/// Searches for coordinators not configured yet. One search runs at a time; it borrows no
/// radio and changes no configuration.
pub(super) async fn discover(
    Extension(s): Extension<ApiState>,
    Extension(p): Extension<Principal>,
    Json(request): Json<DiscoveryRequest>,
) -> ApiResult<Response> {
    s.app.call(&p.0, Action::ConfigurationAccess).await?;
    if let Some(address) = &request.address
        && crate::coordinator_discovery::address(address).is_none()
    {
        return Err(ApiError::invalid(
            "Enter an IP address or host name, optionally with a port.",
        ));
    }
    static SEARCH: std::sync::OnceLock<Arc<Semaphore>> = std::sync::OnceLock::new();
    let _permit = SEARCH
        .get_or_init(|| Arc::new(Semaphore::new(1)))
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            ApiError::new(
                429,
                "resource_limit",
                "A coordinator search is already running.",
            )
        })?;
    let Json(snapshot) = query(&s, &p.0, "configuration", None, PageQuery::default()).await?;
    // A Thread RCP radio is suggested ZigbeeHostStack only where it is on.
    let host_stack = cfg!(feature = "radio-zhs")
        && snapshot["configuration"]["host_stack"]["enabled"] == serde_json::json!(true);
    let report = crate::coordinator_discovery::search(
        request.address.map(|a| a.trim().to_owned()),
        &configured_coordinators(&snapshot),
        host_stack,
    )
    .await;
    remember_found(&report.coordinators, report.address.is_none());
    Ok(([("cache-control", "no-store")], Json(report)).into_response())
}

/// The coordinators the last searches found, by [`crate::coordinator_discovery::Found::key`]:
/// what a reading of their firmware reads. A search replaces them; a look-up of one address adds
/// to them, the oldest giving way beyond the limit.
fn found_coordinators() -> &'static Mutex<Vec<crate::coordinator_discovery::Found>> {
    static FOUND: std::sync::OnceLock<Mutex<Vec<crate::coordinator_discovery::Found>>> =
        std::sync::OnceLock::new();
    FOUND.get_or_init(|| Mutex::new(vec![]))
}
fn remember_found(found: &[crate::coordinator_discovery::Found], search: bool) {
    let mut kept = found_coordinators()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if search {
        kept.clear();
    }
    kept.retain(|old| found.iter().all(|new| new.key() != old.key()));
    kept.extend(found.iter().cloned());
    let over = kept.len().saturating_sub(crate::radio_sweep::COORDINATORS);
    kept.drain(..over);
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ReadRequest {
    /// The found coordinators to read, by their key.
    coordinators: Vec<String>,
    /// Also read USB devices of unknown kind.
    #[serde(default)]
    unknown: bool,
}

/// Readings that run at once; each holds its permit while its answer streams.
const READINGS: usize = 4;

/// Reads which firmware the radios of found coordinators run ([`crate::radio_sweep::read`]):
/// newline-delimited JSON, one line with a coordinator's readings each time one changes, until
/// every radio is read. A client that goes away stops the reading.
pub(super) async fn read(
    Extension(s): Extension<ApiState>,
    Extension(p): Extension<Principal>,
    Json(request): Json<ReadRequest>,
) -> ApiResult<Response> {
    s.app.call(&p.0, Action::ConfigurationAccess).await?;
    if request.coordinators.len() > crate::radio_sweep::COORDINATORS {
        return Err(ApiError::invalid(format!(
            "Read at most {} coordinators at once.",
            crate::radio_sweep::COORDINATORS
        )));
    }
    let found = {
        let kept = found_coordinators()
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        request
            .coordinators
            .iter()
            .map(|key| kept.iter().find(|f| f.key() == *key).cloned())
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| {
                ApiError::new(
                    404,
                    "not_found",
                    "A coordinator to read was not found by the last search. Search again.",
                )
            })?
    };
    static READS: std::sync::OnceLock<Arc<Semaphore>> = std::sync::OnceLock::new();
    let permit = READS
        .get_or_init(|| Arc::new(Semaphore::new(READINGS)))
        .clone()
        .try_acquire_owned()
        .map_err(|_| {
            ApiError::new(
                429,
                "resource_limit",
                "Too many firmware readings are running.",
            )
        })?;
    let Json(snapshot) = query(&s, &p.0, "configuration", None, PageQuery::default()).await?;
    let configured = configured_transports(&snapshot);
    let (updates, received) = tokio::sync::mpsc::channel(16);
    let app = s.app.clone();
    let work = Box::pin(async move {
        let _permit = permit;
        let plan =
            crate::radio_sweep::plan(&found, request.unknown, crate::radio_sweep::Sweep::Full);
        crate::radio_sweep::read(&app.radio_checks, plan, &configured, Some(&updates), None).await;
    });
    // The answer's body drives the reading: when the client goes away, the body and with it the
    // reading are dropped.
    let lines = futures_util::stream::unfold(
        (Some(work), received),
        |(mut work, mut received)| async move {
            loop {
                let update = match work.as_mut() {
                    Some(running) => tokio::select! {
                        biased;
                        update = received.recv() => update,
                        () = running => {
                            work = None;
                            continue;
                        }
                    },
                    None => received.recv().await,
                }?;
                let mut line = serde_json::to_vec(&update).map_err(std::io::Error::other);
                if let Ok(line) = &mut line {
                    line.push(b'\n');
                }
                return Some((line.map(axum::body::Bytes::from), (work, received)));
            }
        },
    );
    let mut response = axum::body::Body::from_stream(lines).into_response();
    let headers = response.headers_mut();
    headers.insert(
        "content-type",
        axum::http::HeaderValue::from_static("application/x-ndjson"),
    );
    headers.insert(
        "cache-control",
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

/// Every configured coordinator, and every network with its radio settings inline, with the
/// transports of its radios, from a configuration snapshot.
fn configured_coordinators(snapshot: &Value) -> Vec<crate::coordinator_discovery::Configured> {
    let mut configured = vec![];
    for kind in ["networks", "coordinators"] {
        for item in snapshot["configuration"][kind]
            .as_array()
            .into_iter()
            .flatten()
        {
            let radios = item["radios"]
                .as_array()
                .map(|r| r.iter().collect())
                .unwrap_or_else(|| vec![item]);
            let transports: Vec<String> = radios
                .into_iter()
                .filter_map(|r| r["transport"].as_str())
                .map(str::to_owned)
                .collect();
            if let (false, Some(id)) = (
                transports.is_empty(),
                item["id"].as_str().and_then(|id| id.parse().ok()),
            ) {
                configured.push(crate::coordinator_discovery::Configured {
                    id,
                    name: item["name"].as_str().unwrap_or_default().to_owned(),
                    transports,
                    mac: item["mac"].as_str().map(str::to_owned),
                    usb: item["usb"].as_str().map(str::to_owned),
                });
            }
        }
    }
    configured
}

/// The transports of every configured radio, from a configuration snapshot.
fn configured_transports(snapshot: &Value) -> Vec<String> {
    let mut configured = vec![];
    for kind in ["networks", "coordinators"] {
        for item in snapshot["configuration"][kind]
            .as_array()
            .into_iter()
            .flatten()
        {
            let radios = item["radios"]
                .as_array()
                .map(|r| r.iter().collect())
                .unwrap_or_else(|| vec![item]);
            configured.extend(
                radios
                    .into_iter()
                    .filter_map(|r| r["transport"].as_str())
                    .map(str::to_owned),
            );
        }
    }
    configured
}

/// Reads the firmware of a radio that is not configured yet, once, so the coordinator form can
/// choose its driver ([`crate::radio_sweep::identify`]). Read-only like a radio check, in turn
/// with the checks; nothing is saved.
pub(super) async fn identify(
    Extension(s): Extension<ApiState>,
    Extension(p): Extension<Principal>,
    Json(request): Json<crate::radio_sweep::Request>,
) -> ApiResult<Response> {
    s.app.call(&p.0, Action::ConfigurationAccess).await?;
    let Json(snapshot) = query(&s, &p.0, "configuration", None, PageQuery::default()).await?;
    let value = crate::radio_sweep::identify(
        &s.app.radio_checks,
        request,
        &configured_transports(&snapshot),
    )
    .await?;
    Ok(([("cache-control", "no-store")], Json(value)).into_response())
}

pub(super) async fn connectors(
    Extension(s): Extension<ApiState>,
    Extension(p): Extension<Principal>,
    Json(request): Json<crate::connector_settings::Draft>,
) -> ApiResult<Response> {
    s.app.call(&p.0, Action::ConfigurationAccess).await?;
    crate::network_configuration::revision(&request.base_revision)?;
    if request.base_fingerprint.as_ref().is_some_and(|v| {
        v.len() != 64
            || !v
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }) {
        return Err(ApiError::invalid("invalid configuration fingerprint"));
    }
    let permit = parser_permit()?;
    let Json(mut snapshot) = query(&s, &p.0, "configuration", None, PageQuery::default()).await?;
    let configuration = snapshot["configuration"].take();
    let settings = request.settings;
    let candidate = tokio::task::spawn_blocking(move || -> ApiResult<_> {
        let _permit = permit;
        let current = serde_json::from_value(configuration).map_err(|_| ApiError::unavailable())?;
        Ok(crate::connector_settings::candidate(&current, settings).map(Box::new))
    })
    .await
    .map_err(|_| ApiError::unavailable())??;
    let value = s
        .app
        .call(
            &p.0,
            Action::ValidateConfiguration {
                candidate,
                base_fingerprint: request.base_fingerprint,
                base_revision: Some(request.base_revision),
                allocation_cost: 1024 * 1024,
            },
        )
        .await?;
    Ok(([("cache-control", "no-store")], Json(value)).into_response())
}
