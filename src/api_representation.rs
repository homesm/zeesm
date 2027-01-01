//! Serialize an authorized object once, with a hard output bound and a strong validator.
use super::*;
use std::io::Write;
const MAX_OBJECT_BYTES: usize = 256 * 1024;
struct Bounded(Vec<u8>);
impl Write for Bounded {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.0.len() + bytes.len() > MAX_OBJECT_BYTES {
            return Err(std::io::Error::other(
                "object representation exceeds budget",
            ));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
pub(super) fn matches(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get_all("if-none-match")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|v| {
            v.split(',').any(|v| {
                let v = v.trim();
                v == "*" || v.strip_prefix("W/").unwrap_or(v) == etag
            })
        })
}
pub(super) fn object(headers: &HeaderMap, value: &Value) -> ApiResult<Response> {
    let bytes = encode(value)?;
    let etag = format!("\"{}\"", hex::encode(Sha256::digest(&bytes)));
    let mut response = if matches(headers, &etag) {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        ([("content-type", "application/json")], bytes).into_response()
    };
    response.headers_mut().insert("etag", etag.parse().unwrap());
    // Conditional requests are explicit; intermediaries must not retain private device records.
    response
        .headers_mut()
        .insert("cache-control", "no-store".parse().unwrap());
    response
        .headers_mut()
        .insert("vary", "Authorization, Cookie".parse().unwrap());
    Ok(response)
}
pub(super) fn encode(value: &Value) -> ApiResult<Vec<u8>> {
    let mut output = Bounded(Vec::new());
    serde_json::to_writer(&mut output, value).map_err(|_| {
        ApiError::new(
            500,
            "representation_limit",
            "object representation exceeds the response budget",
        )
    })?;
    Ok(output.0)
}
