//! Signing-key provider failures over plain HTTP and TLS: the gateway trusts only the
//! configured authority, never forwards bearer tokens and fails closed with 503 while API
//! control continues; a recovered provider is used again after the failure backoff.
use super::*;
use rustls::pki_types::pem::PemObject;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// How the provider answers the next key-set request.
#[derive(Clone)]
enum Reply {
    Keys(Value),
    Status(u16),
    /// A login page instead of a key set.
    Html,
    /// Declares 4 KiB and closes after a few bytes.
    Truncated,
    /// A chunked body larger than the 64 KiB key-set bound, without a length.
    Chunked,
    /// One byte every half second, slower than the five-second fetch deadline.
    Drip,
}
trait Io: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> Io for T {}
struct Provider {
    reply: Arc<Mutex<Reply>>,
    /// Requests whose head arrived, which needs a completed TLS handshake.
    hits: Arc<AtomicUsize>,
    bearer: Arc<AtomicUsize>,
    url: String,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Provider {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Provider {
    async fn start(tls: Option<Arc<rustls::ServerConfig>>, reply: Reply) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let scheme = if tls.is_some() { "https" } else { "http" };
        let url = format!("{scheme}://{}", listener.local_addr().unwrap());
        let reply = Arc::new(Mutex::new(reply));
        let hits = Arc::new(AtomicUsize::new(0));
        let bearer = Arc::new(AtomicUsize::new(0));
        let task = tokio::spawn({
            let (reply, hits, bearer) = (reply.clone(), hits.clone(), bearer.clone());
            async move {
                loop {
                    let Ok((socket, _)) = listener.accept().await else {
                        return;
                    };
                    let (tls, reply, hits, bearer) =
                        (tls.clone(), reply.clone(), hits.clone(), bearer.clone());
                    tokio::spawn(async move {
                        let stream: Box<dyn Io> = match tls {
                            Some(config) => {
                                match tokio_rustls::TlsAcceptor::from(config).accept(socket).await {
                                    Ok(stream) => Box::new(stream),
                                    Err(_) => return,
                                }
                            }
                            None => Box::new(socket),
                        };
                        serve(stream, reply, hits, bearer).await;
                    });
                }
            }
        });
        Self {
            reply,
            hits,
            bearer,
            url,
            task,
        }
    }
    fn set(&self, reply: Reply) {
        *self.reply.lock().unwrap() = reply;
    }
}
async fn serve(
    mut stream: Box<dyn Io>,
    reply: Arc<Mutex<Reply>>,
    hits: Arc<AtomicUsize>,
    bearer: Arc<AtomicUsize>,
) {
    let mut head = Vec::new();
    let mut byte = [0; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > 16 * 1024 || stream.read(&mut byte).await.unwrap_or(0) == 0 {
            return;
        }
        head.push(byte[0]);
    }
    hits.fetch_add(1, Ordering::SeqCst);
    if String::from_utf8_lossy(&head)
        .to_ascii_lowercase()
        .contains("\r\nauthorization:")
    {
        bearer.fetch_add(1, Ordering::SeqCst);
    }
    let reply = reply.lock().unwrap().clone();
    let _ = match reply {
        Reply::Keys(document) => {
            let body = document.to_string();
            stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nCache-Control: max-age=1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await
        }
        Reply::Status(status) => {
            stream.write_all(format!("HTTP/1.1 {status} Provider error\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}").as_bytes()).await
        }
        Reply::Html => {
            let body = "<html><body>Sign in</body></html>";
            stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await
        }
        Reply::Truncated => {
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 4096\r\nConnection: close\r\n\r\n{\"keys\":[").await
        }
        Reply::Chunked => {
            let mut result = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n").await;
            for _ in 0..9 {
                if result.is_err() {
                    break;
                }
                result = stream
                    .write_all(format!("2000\r\n{}\r\n", " ".repeat(8192)).as_bytes())
                    .await;
            }
            result.and(stream.write_all(b"0\r\n\r\n").await)
        }
        Reply::Drip => {
            let mut result = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 64\r\nConnection: close\r\n\r\n").await;
            for _ in 0..20 {
                if result.is_err() {
                    break;
                }
                tokio::time::sleep(Wait::from_millis(500)).await;
                result = stream.write_all(b" ").await;
            }
            result
        }
    };
    let _ = stream.shutdown().await;
}
pub(super) fn openssl(arguments: &[&str], directory: &std::path::Path) {
    assert!(
        Command::new("openssl")
            .args(arguments)
            .current_dir(directory)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success(),
        "openssl {arguments:?}"
    );
}
/// A private certificate authority and two server certificates it signed: one for
/// 127.0.0.1 and one for another name.
pub(super) fn authority(
    directory: &std::path::Path,
) -> (Arc<rustls::ServerConfig>, Arc<rustls::ServerConfig>) {
    openssl(
        &[
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:P-256",
            "-nodes",
            "-days",
            "1",
            "-subj",
            "/CN=zeesm test issuer CA",
            "-addext",
            "basicConstraints=critical,CA:TRUE",
            "-addext",
            "keyUsage=critical,keyCertSign",
            "-keyout",
            "ca.key",
            "-out",
            "ca.pem",
        ],
        directory,
    );
    let server = |name: &str, alternative: &str| {
        std::fs::write(
            directory.join(format!("{name}.ext")),
            format!("subjectAltName={alternative}\nbasicConstraints=critical,CA:FALSE\nextendedKeyUsage=serverAuth\n"),
        )
        .unwrap();
        openssl(
            &[
                "req",
                "-newkey",
                "ec",
                "-pkeyopt",
                "ec_paramgen_curve:P-256",
                "-nodes",
                "-subj",
                &format!("/CN={name}"),
                "-keyout",
                &format!("{name}.key"),
                "-out",
                &format!("{name}.csr"),
            ],
            directory,
        );
        openssl(
            &[
                "x509",
                "-req",
                "-in",
                &format!("{name}.csr"),
                "-CA",
                "ca.pem",
                "-CAkey",
                "ca.key",
                "-CAcreateserial",
                "-days",
                "1",
                "-extfile",
                &format!("{name}.ext"),
                "-out",
                &format!("{name}.pem"),
            ],
            directory,
        );
        let chain = std::fs::read(directory.join(format!("{name}.pem"))).unwrap();
        let key = std::fs::read(directory.join(format!("{name}.key"))).unwrap();
        Arc::new(
            rustls::ServerConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                rustls::pki_types::CertificateDer::pem_slice_iter(&chain)
                    .collect::<Result<Vec<_>, _>>()
                    .unwrap(),
                rustls::pki_types::PrivateKeyDer::from_pem_slice(&key).unwrap(),
            )
            .unwrap(),
        )
    };
    (
        server("loopback", "IP:127.0.0.1"),
        server("other", "DNS:other.invalid"),
    )
}
async fn apply(
    w: &World,
    issuer: &Issuer,
    jwks_url: &str,
    authority: Option<std::path::PathBuf>,
) -> Value {
    use super::super::configuration_apply_tests::*;
    let (current, mut config) = candidate(w).await;
    config.mcp = zeesm::config::Mcp {
        enabled: true,
        resource: format!("{}/mcp", w.url),
        issuer: issuer.url.clone(),
        jwks_url: jwks_url.into(),
        jwks_ca_file: authority,
        principals: vec![zeesm::config::McpPrincipal {
            subject: "integration-client".into(),
            scopes: vec!["read".into(), "control".into()],
            networks: vec![],
            resources: vec![],
        }],
        excluded_networks: vec![],
    };
    let receipt = accepted(w, &application(&config, &current["revision"])).await;
    outcome(w, receipt["operation_id"].as_str().unwrap()).await
}
async fn listed(w: &World, token: &str) -> (u16, Value) {
    let response = w
        .client
        .post(format!("{}/mcp", w.url))
        .bearer_auth(token)
        .header("accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", "2026-07-28")
        .header("Mcp-Method", "tools/list")
        .json(&message("2026-07-28", "tools/list", json!({})))
        .send()
        .await
        .unwrap();
    (response.status().as_u16(), response.json().await.unwrap())
}
/// Poll every quarter second, within the failure backoff and a refresh, until the answer
/// has `status`.
async fn settles(w: &World, token: &str, status: u16) -> Value {
    let deadline = tokio::time::Instant::now() + Wait::from_secs(12);
    loop {
        let (got, body) = listed(w, token).await;
        if got == status {
            return body;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "MCP stayed at {got} instead of {status}: {body}"
        );
        tokio::time::sleep(Wait::from_millis(250)).await;
    }
}

#[tokio::test]
async fn mcp_http_jwks_tls_trusts_only_the_configured_authority() {
    let w = World::start(false).await;
    let issuer = Issuer::start().await;
    let (loopback, other) = authority(w.dir.path());
    let keys = json!({"keys":[jwk(&issuer.key,"one")]});
    let provider = Provider::start(Some(loopback), Reply::Keys(keys.clone())).await;
    let token = issuer.token(&w, "read");
    let jwks = format!("{}/keys", provider.url);
    // Public roots do not include a private authority: the handshake fails before any
    // request, so no bearer token can reach the provider.
    assert_eq!(apply(&w, &issuer, &jwks, None).await["status"], "succeeded");
    let (status, body) = listed(&w, &token).await;
    assert_eq!(status, 503, "{body}");
    assert_eq!(body["code"], "authorization_unavailable");
    assert_eq!(provider.hits.load(Ordering::SeqCst), 0);
    let (_, component) = w.component().await;
    assert_eq!(
        execute(
            &w,
            "component",
            &component,
            "switch.set",
            json!({"on":true})
        )
        .await["status"],
        "succeeded"
    );
    // The configured authority is trusted for this endpoint.
    let ca = w.dir.path().join("ca.pem");
    assert_eq!(
        apply(&w, &issuer, &jwks, Some(ca.clone())).await["status"],
        "succeeded"
    );
    let tools = settles(&w, &token, 200).await;
    assert!(tools["result"]["tools"].is_array(), "{tools}");
    assert_eq!(provider.hits.load(Ordering::SeqCst), 1);
    // A certificate from the same authority for another name is refused.
    let renamed = Provider::start(Some(other), Reply::Keys(keys)).await;
    let jwks = format!("{}/keys", renamed.url);
    assert_eq!(
        apply(&w, &issuer, &jwks, Some(ca.clone())).await["status"],
        "succeeded"
    );
    let (status, _) = listed(&w, &token).await;
    assert_eq!(status, 503);
    assert_eq!(renamed.hits.load(Ordering::SeqCst), 0);
    // An authority needs HTTPS and an absolute path; an unreadable or empty file refuses the
    // configuration before activation, and the active connector keeps working.
    let jwks = format!("{}/keys", provider.url);
    assert_eq!(
        apply(&w, &issuer, &jwks, Some(ca.clone())).await["status"],
        "succeeded"
    );
    settles(&w, &token, 200).await;
    std::fs::write(w.dir.path().join("empty.pem"), "not a certificate\n").unwrap();
    for (url, path) in [
        ("http://127.0.0.1:1/keys".to_owned(), ca.clone()),
        (jwks.clone(), std::path::PathBuf::from("ca.pem")),
        (jwks.clone(), w.dir.path().join("missing.pem")),
        (jwks.clone(), w.dir.path().join("empty.pem")),
    ] {
        use super::super::configuration_apply_tests::*;
        let (current, mut config) = candidate(&w).await;
        config.mcp.jwks_url = url.clone();
        config.mcp.jwks_ca_file = Some(path.clone());
        let response = w
            .submit_settled(&application(&config, &current["revision"]))
            .await;
        let status = response.status().as_u16();
        let body: Value = response.json().await.unwrap();
        let refused = if status == 202 {
            outcome(&w, body["operation_id"].as_str().unwrap()).await
        } else {
            json!({"status":"refused","code":body["code"]})
        };
        assert_ne!(refused["status"], "succeeded", "{url} {path:?}: {refused}");
        let (status, body) = listed(&w, &token).await;
        assert_eq!(status, 200, "{url} {path:?}: {body}");
    }
    assert_eq!(provider.bearer.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn mcp_http_provider_faults_fail_closed_and_recover_after_backoff() {
    let w = World::start(false).await;
    let issuer = Issuer::start().await;
    let (loopback, _) = authority(w.dir.path());
    let keys = Reply::Keys(json!({"keys":[jwk(&issuer.key,"one")]}));
    let provider = Provider::start(Some(loopback), keys.clone()).await;
    let jwks = format!("{}/keys", provider.url);
    let ca = w.dir.path().join("ca.pem");
    assert_eq!(
        apply(&w, &issuer, &jwks, Some(ca)).await["status"],
        "succeeded"
    );
    let token = issuer.token(&w, "read");
    settles(&w, &token, 200).await;
    let (_, component) = w.component().await;
    for (name, fault) in [
        ("server error", Reply::Status(500)),
        ("missing key set", Reply::Status(404)),
        ("rate limited", Reply::Status(429)),
        ("login page", Reply::Html),
        ("truncated body", Reply::Truncated),
        ("oversized chunked body", Reply::Chunked),
        ("slow body", Reply::Drip),
    ] {
        provider.set(fault);
        // The one-second key cache expires; the next refresh meets the fault.
        let body = settles(&w, &token, 503).await;
        assert_eq!(body["code"], "authorization_unavailable", "{name}: {body}");
        assert_eq!(
            execute(&w, "component", &component, "switch.toggle", json!({})).await["status"],
            "succeeded",
            "{name}"
        );
        provider.set(keys.clone());
        settles(&w, &token, 200).await;
    }
    assert_eq!(provider.bearer.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn mcp_http_keys_without_an_algorithm_member_follow_their_key_type() {
    let w = World::start(false).await;
    let issuer = Issuer::start().await;
    let mut key = jwk(&issuer.key, "one");
    key.as_object_mut().unwrap().remove("alg");
    *issuer.document.lock().unwrap() = json!({"keys":[key]});
    enable(&w, &issuer, vec![]).await;
    let (status, body) = listed(&w, &issuer.token(&w, "read")).await;
    assert_eq!(status, 200, "{body}");
    // The key type admits only its own algorithm.
    let confused = signed(
        &issuer.key,
        json!({"alg":"RS256","kid":"one","typ":"at+jwt"}),
        issuer.claims(&w, "read"),
    );
    assert_eq!(listed(&w, &confused).await.0, 401);
    assert_eq!(issuer.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn mcp_http_key_sets_without_freshness_serve_until_the_refresh_interval() {
    let w = World::start(false).await;
    let issuer = Issuer::start().await;
    for directive in ["no-cache", "no-store", "max-age=0"] {
        *issuer.cache.lock().unwrap() = directive.into();
        enable(&w, &issuer, vec![]).await;
        let before = issuer.hits.load(Ordering::SeqCst);
        let token = issuer.token(&w, "read");
        // Two seconds of requests: a key set without freshness is neither fetched again for
        // each request nor missing between refreshes.
        for _ in 0..10 {
            let (status, body) = listed(&w, &token).await;
            assert_eq!(status, 200, "{directive}: {body}");
            tokio::time::sleep(Wait::from_millis(200)).await;
        }
        assert_eq!(
            issuer.hits.load(Ordering::SeqCst),
            before + 1,
            "{directive}"
        );
    }
}
