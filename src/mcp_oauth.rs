//! On-demand, bounded public signing-key cache. No tokens or token-supplied URLs are retained.
use crate::config::Mcp;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::Jwk};
use serde::Deserialize;
use serde_json::Value;
use std::sync::Mutex;
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};

/// Freshness of a key set whose response carries none, and the longest refresh throttle.
const UNCACHED_SECONDS: u64 = 30;

struct Key {
    algorithm: Algorithm,
    key: DecodingKey,
}
struct Cache {
    keys: BTreeMap<String, Arc<Key>>,
    expires: Instant,
    next_refresh: Instant,
}
pub struct Verifier {
    config: Arc<Mcp>,
    client: reqwest::Client,
    cache: Mutex<Cache>,
    checks: std::sync::Mutex<crate::limits::Limits>,
    jobs: Arc<tokio::sync::Semaphore>,
}
pub struct Identity {
    pub principal: String,
    pub scopes: Vec<String>,
    pub expires: i64,
}
#[derive(Clone, Deserialize)]
struct Claims {
    iss: String,
    sub: String,
    aud: Value,
    exp: i64,
    #[serde(default)]
    nbf: Option<i64>,
    #[serde(default)]
    iat: Option<i64>,
    /// The granted scopes as RFC 9068 names them (RFC 8693 section 4.2): one space-separated
    /// string.
    #[serde(default)]
    scope: Option<String>,
    /// The same scopes as an array or a space-separated string, the form some authorization
    /// servers (Authelia among them) issue instead of `scope`.
    #[serde(default)]
    scp: Option<Scp>,
}
#[derive(Clone, Deserialize)]
#[serde(untagged)]
enum Scp {
    List(Vec<String>),
    Text(String),
}
/// The longest scope text a token may carry, as one space-separated string.
const SCOPE_BYTES: usize = 1024;
type Scopes<'a> = std::collections::BTreeSet<&'a str>;
/// The scopes a space-separated scope string names; none beyond the text bound.
fn words(text: &str) -> Option<Scopes<'_>> {
    (text.len() <= SCOPE_BYTES).then(|| text.split(' ').filter(|t| !t.is_empty()).collect())
}
/// The scopes an array names; none beyond the text bound or with an empty scope or one that
/// holds a space.
fn listed(items: &[String]) -> Option<Scopes<'_>> {
    (items.iter().map(|s| s.len() + 1).sum::<usize>() <= SCOPE_BYTES + 1
        && items.iter().all(|s| !s.is_empty() && !s.contains(' ')))
    .then(|| items.iter().map(String::as_str).collect())
}
impl Claims {
    /// The scopes the token grants: from `scope`, or from `scp` when `scope` is absent. A
    /// token naming both must name the same scopes in each. None when it names neither, or a
    /// form it names is malformed.
    fn granted(&self) -> Option<Scopes<'_>> {
        let scp = match &self.scp {
            None => None,
            Some(Scp::Text(text)) => Some(words(text)?),
            Some(Scp::List(items)) => Some(listed(items)?),
        };
        match (self.scope.as_deref().map(words), scp) {
            (Some(scope), Some(scp)) => scope.filter(|scope| *scope == scp),
            (Some(scope), None) => scope,
            (None, scp) => scp,
        }
    }
}
#[derive(Clone, Copy)]
pub enum Error {
    Missing,
    Invalid,
    Scope,
    Unavailable,
    Rate,
}
impl Verifier {
    /// `authorities`, read before activation, replace the public roots for the JWKS endpoint.
    pub fn new(
        config: Arc<Mcp>,
        authorities: Option<Vec<reqwest::Certificate>>,
    ) -> anyhow::Result<Self> {
        let mut client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy();
        if let Some(roots) = authorities {
            client = client.tls_built_in_root_certs(false);
            for root in roots {
                client = client.add_root_certificate(root);
            }
        }
        Ok(Self {
            config,
            client: client.build()?,
            cache: Mutex::new(Cache {
                keys: BTreeMap::new(),
                expires: Instant::now(),
                next_refresh: Instant::now(),
            }),
            checks: Default::default(),
            jobs: Arc::new(tokio::sync::Semaphore::new(2)),
        })
    }
    async fn key(&self, kid: &str) -> Result<Arc<Key>, Error> {
        {
            let mut cache = self.cache.lock().unwrap();
            let now = Instant::now();
            if now < cache.expires
                && let Some(key) = cache.keys.get(kid)
            {
                return Ok(key.clone());
            }
            if now < cache.next_refresh {
                return Err(if now < cache.expires {
                    Error::Invalid
                } else {
                    Error::Unavailable
                });
            }
            // This request refreshes; meanwhile others use fresh cached keys or answer 503.
            cache.next_refresh = now + Duration::from_secs(5);
        }
        let fetched = self.fetch().await;
        let mut cache = self.cache.lock().unwrap();
        let (keys, ttl) = match fetched {
            Ok(result) => result,
            Err(error) => {
                cache.next_refresh = Instant::now() + Duration::from_secs(5);
                return Err(error);
            }
        };
        cache.keys = keys;
        cache.expires = Instant::now() + ttl;
        cache.next_refresh = Instant::now()
            + ttl.clamp(
                Duration::from_secs(1),
                Duration::from_secs(UNCACHED_SECONDS),
            );
        cache.keys.get(kid).cloned().ok_or(Error::Invalid)
    }
    async fn fetch(&self) -> Result<(BTreeMap<String, Arc<Key>>, Duration), Error> {
        let mut response = self
            .client
            .get(&self.config.jwks_url)
            .header("cache-control", "no-cache")
            .send()
            .await
            .map_err(|_| Error::Unavailable)?;
        if !response.status().is_success() || response.content_length().is_some_and(|n| n > 65536) {
            return Err(Error::Unavailable);
        }
        let directives = response
            .headers()
            .get("cache-control")
            .and_then(|h| h.to_str().ok())
            .unwrap_or("");
        let mut ttl = 300;
        for directive in directives.split(',').map(str::trim) {
            if directive == "no-store" || directive == "no-cache" {
                ttl = 0;
                break;
            }
            if let Some(value) = directive.strip_prefix("max-age=") {
                ttl = value
                    .trim_matches('"')
                    .parse::<u64>()
                    .unwrap_or(0)
                    .min(3600);
            }
        }
        let age = response
            .headers()
            .get("age")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        ttl = ttl.saturating_sub(age);
        // A key set without freshness (no-cache, no-store, max-age=0 or stale on arrival)
        // stays usable until the next refresh may run, instead of failing every request in
        // between; the keys are public and a withdrawn key stays usable at most this long.
        if ttl == 0 {
            ttl = UNCACHED_SECONDS;
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Error::Unavailable)? {
            if bytes.len() + chunk.len() > 65536 {
                return Err(Error::Unavailable);
            }
            bytes.extend_from_slice(&chunk);
        }
        if !crate::json_input::allowed(&bytes) {
            return Err(Error::Unavailable);
        }
        let document: Value = serde_json::from_slice(&bytes).map_err(|_| Error::Unavailable)?;
        let entries = document["keys"].as_array().ok_or(Error::Unavailable)?;
        if entries.is_empty() || entries.len() > 16 {
            return Err(Error::Unavailable);
        }
        let mut keys = BTreeMap::new();
        let mut identities = std::collections::BTreeSet::new();
        for value in entries {
            let kid = value["kid"].as_str().ok_or(Error::Unavailable)?;
            if kid.is_empty() || kid.len() > 128 || !identities.insert(kid) {
                return Err(Error::Unavailable);
            }
            if value.get("use").is_some_and(|v| v != "sig")
                || value
                    .get("key_ops")
                    .is_some_and(|v| v != &serde_json::json!(["verify"]))
            {
                continue;
            }
            if ["d", "p", "q", "k"].iter().any(|k| value.get(k).is_some()) {
                return Err(Error::Unavailable);
            }
            // `alg` is optional in a JWK (RFC 7517); without it the key type names the one
            // allowed algorithm for that type, which the token header must then name.
            let algorithm = match value.get("alg").map(Value::as_str) {
                Some(Some("RS256")) | None
                    if value["kty"] == "RSA"
                        && value["n"]
                            .as_str()
                            .is_some_and(|n| (342..=684).contains(&n.len()))
                        && value["e"].as_str().is_some_and(|e| e.len() <= 12) =>
                {
                    Algorithm::RS256
                }
                Some(Some("ES256")) | None if value["kty"] == "EC" && value["crv"] == "P-256" => {
                    Algorithm::ES256
                }
                Some(Some("EdDSA")) | None
                    if value["kty"] == "OKP" && value["crv"] == "Ed25519" =>
                {
                    Algorithm::EdDSA
                }
                _ => continue,
            };
            let decode = |field: &str| -> Result<Vec<u8>, Error> {
                URL_SAFE_NO_PAD
                    .decode(value[field].as_str().ok_or(Error::Unavailable)?)
                    .map_err(|_| Error::Unavailable)
            };
            match algorithm {
                Algorithm::RS256 => {
                    let n = decode("n")?;
                    let e = decode("e")?;
                    if !(256..=512).contains(&n.len())
                        || n[0] == 0
                        || (n.len() == 256 && n[0] < 128)
                        || e.is_empty()
                        || e.len() > 8
                        || e[0] == 0
                    {
                        return Err(Error::Unavailable);
                    }
                }
                Algorithm::ES256 if decode("x")?.len() != 32 || decode("y")?.len() != 32 => {
                    return Err(Error::Unavailable);
                }
                Algorithm::EdDSA if decode("x")?.len() != 32 => return Err(Error::Unavailable),
                _ => {}
            }
            let jwk: Jwk = serde_json::from_value(value.clone()).map_err(|_| Error::Unavailable)?;
            let key = DecodingKey::from_jwk(&jwk).map_err(|_| Error::Unavailable)?;
            keys.insert(kid.into(), Arc::new(Key { algorithm, key }));
        }
        if keys.is_empty() {
            return Err(Error::Unavailable);
        }
        Ok((keys, Duration::from_secs(ttl)))
    }
    pub async fn authenticate(&self, token: &str) -> Result<Identity, Error> {
        if !self.checks.lock().unwrap().session_probe() {
            return Err(Error::Rate);
        }
        if token.len() > 8192 {
            return Err(Error::Invalid);
        }
        let header = decode_header(token).map_err(|_| Error::Invalid)?;
        // RFC 9068 access-token typing prevents accepting an ID token as a resource token.
        if !header.typ.as_deref().is_some_and(|typ| {
            typ.eq_ignore_ascii_case("at+jwt") || typ.eq_ignore_ascii_case("application/at+jwt")
        }) || !matches!(
            header.alg,
            Algorithm::RS256 | Algorithm::ES256 | Algorithm::EdDSA
        ) {
            return Err(Error::Invalid);
        }
        let representation = serde_json::to_value(&header).map_err(|_| Error::Invalid)?;
        if ["jku", "x5u", "jwk", "crit", "b64"]
            .iter()
            .any(|k| representation.get(k).is_some_and(|v| !v.is_null()))
        {
            return Err(Error::Invalid);
        }
        let kid = header
            .kid
            .as_deref()
            .filter(|v| !v.is_empty() && v.len() <= 128)
            .ok_or(Error::Invalid)?;
        let key = self.key(kid).await?;
        if header.alg != key.algorithm {
            return Err(Error::Invalid);
        }
        let slot = self
            .jobs
            .clone()
            .try_acquire_owned()
            .map_err(|_| Error::Rate)?;
        let config = self.config.clone();
        let token = token.to_owned();
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            Self::verify(&config, &key, &token)
        })
        .await
        .map_err(|_| Error::Unavailable)?
    }
    fn verify(config: &Mcp, key: &Key, token: &str) -> Result<Identity, Error> {
        let mut validation = Validation::new(key.algorithm);
        validation.leeway = 0;
        validation.validate_nbf = true;
        validation.set_issuer(&[&config.issuer]);
        validation.set_audience(&[&config.resource]);
        validation.set_required_spec_claims(&["iss", "sub", "aud", "exp"]);
        let claims = decode::<Claims>(token, &key.key, &validation)
            .map_err(|_| Error::Invalid)?
            .claims;
        let now = chrono::Utc::now().timestamp();
        if claims.iss != config.issuer
            || claims.sub.is_empty()
            || claims.sub.len() > 256
            || claims.exp <= now
            || claims.nbf.is_some_and(|n| n > now)
            || claims.iat.is_some_and(|n| n > now + 30)
            || !(claims.aud == config.resource
                || claims
                    .aud
                    .as_array()
                    .is_some_and(|a| a.len() <= 8 && a.iter().any(|v| v == &config.resource)))
        {
            return Err(Error::Invalid);
        }
        let granted = claims.granted().ok_or(Error::Invalid)?;
        let grant = config
            .principals
            .iter()
            .find(|p| p.subject == claims.sub)
            .ok_or(Error::Invalid)?;
        let scopes: Vec<_> = grant
            .scopes
            .iter()
            .filter(|s| granted.contains(s.as_str()))
            .cloned()
            .collect();
        if !scopes.iter().any(|s| s == "read") {
            return Err(Error::Scope);
        }
        Ok(Identity {
            principal: config.principal(&claims.sub),
            scopes,
            expires: claims.exp,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn granted(scopes: Value) -> Option<Vec<String>> {
        let mut claims = json!({"iss":"https://issuer.example","sub":"assistant","aud":"https://gateway.example/mcp","exp":1});
        claims
            .as_object_mut()
            .unwrap()
            .extend(scopes.as_object().unwrap().clone());
        let claims: Claims = serde_json::from_value(claims).unwrap();
        claims
            .granted()
            .map(|set| set.into_iter().map(str::to_owned).collect())
    }
    #[test]
    fn scopes_come_from_the_scope_string_or_the_scp_form() {
        let both = Some(vec!["control".to_owned(), "read".to_owned()]);
        assert_eq!(granted(json!({"scope":"read control"})), both);
        assert_eq!(granted(json!({"scp":["read","control"]})), both);
        assert_eq!(granted(json!({"scp":"control read"})), both);
        assert_eq!(
            granted(json!({"scope":"read control","scp":["control","read"]})),
            both
        );
        // An empty grant is a grant of nothing, which the gateway refuses for lack of read.
        assert_eq!(granted(json!({"scope":""})), Some(vec![]));
        // No scope claim, disagreeing forms and malformed arrays are refused.
        assert_eq!(granted(json!({})), None);
        assert_eq!(
            granted(json!({"scope":"read control","scp":["read"]})),
            None
        );
        assert_eq!(granted(json!({"scp":["read control"]})), None);
        assert_eq!(granted(json!({"scp":["read",""]})), None);
        assert_eq!(granted(json!({"scope":"read","scp":[""]})), None);
        assert_eq!(
            granted(json!({"scope":format!("read {}", "x".repeat(SCOPE_BYTES))})),
            None
        );
        let many = (0..200).map(|i| format!("scope{i}")).collect::<Vec<_>>();
        assert_eq!(granted(json!({"scp":many})), None);
    }
}
