//! On-demand local CLI client, authenticated by the daemon's Unix peer policy.
use anyhow::{Context, Result, bail};
use axum::body::{Body, to_bytes};
use chrono::{Duration, Utc};
use hyper::{Method, Request};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{io::Read, path::Path};
use uuid::Uuid;

pub fn read_document(path: &Path) -> Result<Value> {
    let mut bytes = vec![];
    std::fs::File::open(path)?
        .take(16 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > 16 * 1024 {
        bail!("administration document exceeds 16 KiB");
    }
    Ok(serde_json::from_slice(&bytes)?)
}
pub async fn request(
    socket: &Path,
    method: Method,
    path: &str,
    value: Option<Value>,
) -> Result<Value> {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let stream = tokio::net::UnixStream::connect(socket)
            .await
            .context("cannot connect to local daemon socket")?;
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        let connection = tokio::spawn(async move {
            let _ = connection.await;
        });
        let result = async {
            let body = value
                .map(|v| serde_json::to_vec(&v))
                .transpose()?
                .unwrap_or_default();
            let request = Request::builder()
                .method(method)
                .uri(path)
                .header("Host", "localhost")
                .header("Content-Type", "application/json")
                .body(Body::from(body))?;
            let response = sender.send_request(request).await?;
            let status = response.status();
            let bytes = to_bytes(Body::new(response.into_body()), 256 * 1024)
                .await
                .map_err(|e| anyhow::anyhow!("bounded local API response: {e}"))?;
            let value: Value = serde_json::from_slice(&bytes)?;
            if !status.is_success() {
                bail!(
                    "{}: {}",
                    value["code"].as_str().unwrap_or("api_error"),
                    value["message"]
                        .as_str()
                        .unwrap_or("local API rejected request")
                );
            }
            Ok::<_, anyhow::Error>(value)
        }
        .await;
        connection.abort();
        result
    })
    .await
    .context("local API deadline elapsed")?
}
/// Reserve a private destination before issuing a secret. Never print its value.
pub async fn credential(
    socket: &Path,
    endpoint: &str,
    mut body: Value,
    output: &Path,
) -> Result<Value> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let object = body
        .as_object_mut()
        .context("credential request must be a JSON object")?;
    object.entry("request_id").or_insert(json!(Uuid::new_v4()));
    object
        .entry("admit_before")
        .or_insert(json!((Utc::now() + Duration::seconds(30)).to_rfc3339()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(output)
        .context("credential output must be a new private file")?;
    let result = async {
        let mut value = request(socket, Method::POST, endpoint, Some(body)).await?;
        let token = value
            .as_object_mut()
            .and_then(|o| o.remove("token"))
            .context(
                "secret is not retained after issuance; explicitly rotate to obtain a new secret",
            )?;
        let token = token
            .as_str()
            .context("credential response contained no secret")?;
        file.write_all(token.as_bytes())
            .context("cannot save token; rotate credential to recover")?;
        file.write_all(b"\n")?;
        file.sync_all()
            .context("cannot sync token; rotate credential to recover")?;
        value["token_file"] = json!(output);
        Ok(value)
    }
    .await;
    drop(file);
    if result.is_err() {
        let _ = std::fs::remove_file(output);
    }
    result
}
