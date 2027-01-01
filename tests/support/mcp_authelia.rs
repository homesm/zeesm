//! Deployment validation with a second authorization server: Authelia, a small and common
//! OpenID Connect provider, runs in its own container under its own host name on a Docker
//! network and serves HTTPS under a private certificate authority, as an issuer on another host
//! would. `tools/validate_mcp_authelia.py` starts the container and runs this test in another
//! one on the same network; the test writes Authelia's configuration into their shared
//! directory and restarts it by writing a new run number (`tests/fixtures/authelia/supervise.sh`).
//! The gateway checks the provider's RFC 9068 access tokens: issuance through client credentials,
//! scopes, audience, enrolled subjects, expiry, and signing-key rotation and retirement.
use super::issuer::{becomes, claims_of, enrol, header};
use super::*;

const OTHER_RESOURCE: &str = "https://other.invalid/mcp";
/// Authelia's listening port inside its container.
const PORT: u16 = 9091;

struct Authelia {
    shared: std::path::PathBuf,
    url: String,
    run: u32,
    http: Client,
}
impl Authelia {
    /// The shared directory and host name the harness gives the test.
    fn from_environment() -> Self {
        let shared = std::path::PathBuf::from(
            std::env::var("ZEESM_EXTERNAL_ISSUER_DIR")
                .expect("ZEESM_EXTERNAL_ISSUER_DIR names the directory shared with Authelia"),
        );
        let host = std::env::var("ZEESM_EXTERNAL_ISSUER_HOST")
            .expect("ZEESM_EXTERNAL_ISSUER_HOST names Authelia's host on the Docker network");
        authority(&shared, &host);
        let pem = std::fs::read(shared.join("ca.pem")).unwrap();
        Self {
            url: format!("https://{host}:{PORT}"),
            http: Client::builder()
                .add_root_certificate(reqwest::Certificate::from_pem(&pem).unwrap())
                .build()
                .unwrap(),
            shared,
            run: 0,
        }
    }
    /// (Re)start Authelia with this configuration and wait until its key set lists `kid`.
    async fn serve(&mut self, configuration: &str, kid: &str) {
        std::fs::write(self.shared.join("configuration.yml"), configuration).unwrap();
        self.run += 1;
        std::fs::write(self.shared.join("run"), self.run.to_string()).unwrap();
        let deadline = tokio::time::Instant::now() + Wait::from_secs(90);
        loop {
            if let Ok(response) = self
                .http
                .get(format!("{}/jwks.json", self.url))
                .send()
                .await
                && response.status() == 200
                && let Ok(keys) = response.json::<Value>().await
                && keys["keys"]
                    .as_array()
                    .is_some_and(|keys| keys.iter().any(|k| k["kid"] == kid))
            {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "Authelia run {} did not serve key {kid} within 90 s; see {}",
                self.run,
                self.shared
                    .join(format!("authelia-{}.log", self.run))
                    .display()
            );
            tokio::time::sleep(Wait::from_millis(500)).await;
        }
    }
    /// The token endpoint's status and body for a client-credentials request with `form`.
    async fn request(&self, client: &str, form: &[(&str, &str)]) -> (u16, Value) {
        let response = self
            .http
            .post(format!("{}/api/oidc/token", self.url))
            .basic_auth(client, Some(secret(client)))
            .form(&[&[("grant_type", "client_credentials")], form].concat())
            .send()
            .await
            .unwrap();
        (response.status().as_u16(), response.json().await.unwrap())
    }
    /// A client-credentials access token for `audience` with these scopes: the status and body
    /// of the token endpoint's answer.
    async fn token(&self, client: &str, scope: &str, audience: &str) -> (u16, Value) {
        self.request(client, &[("scope", scope), ("audience", audience)])
            .await
    }
    async fn access(&self, client: &str, scope: &str, audience: &str) -> String {
        let (status, body) = self.token(client, scope, audience).await;
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["token_type"], "bearer", "{body}");
        body["access_token"].as_str().unwrap().to_owned()
    }
}
fn secret(client: &str) -> String {
    format!("{client}-secret-for-the-zeesm-validation")
}
/// A private authority and a server certificate for Authelia's host name, written into the
/// shared directory; signing keys `k1` to `k3` beside them.
fn authority(shared: &std::path::Path, host: &str) {
    use super::provider::openssl;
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
        shared,
    );
    std::fs::write(
        shared.join("issuer.ext"),
        format!("subjectAltName=DNS:{host}\nbasicConstraints=critical,CA:FALSE\nextendedKeyUsage=serverAuth\n"),
    )
    .unwrap();
    for arguments in [
        vec![
            "req",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:P-256",
            "-nodes",
            "-subj",
            "/CN=issuer",
            "-keyout",
            "issuer.key",
            "-out",
            "issuer.csr",
        ],
        vec![
            "x509",
            "-req",
            "-in",
            "issuer.csr",
            "-CA",
            "ca.pem",
            "-CAkey",
            "ca.key",
            "-CAcreateserial",
            "-days",
            "1",
            "-extfile",
            "issuer.ext",
            "-out",
            "issuer.pem",
        ],
    ] {
        openssl(&arguments, shared);
    }
    for kid in ["k1", "k2", "k3"] {
        openssl(
            &[
                "genpkey",
                "-algorithm",
                "RSA",
                "-pkeyopt",
                "rsa_keygen_bits:2048",
                "-out",
                &format!("{kid}.pem"),
            ],
            shared,
        );
    }
}
/// Indent a PEM block for a YAML literal at `depth` spaces.
fn block(pem: &str, depth: usize) -> String {
    pem.lines()
        .map(|line| format!("{}{line}\n", " ".repeat(depth)))
        .collect()
}
/// Authelia's configuration: HTTPS with the private authority's certificate, these signing
/// keys in order (the first one signs), and three client-credentials clients. State that is not
/// for the test stays inside the container; its secrets stay the same across restarts, since
/// the storage they encrypt does.
fn configuration(
    shared: &std::path::Path,
    resource: &str,
    keys: &[&str],
    secrets: &[String; 4],
) -> String {
    let jwks: String = keys
        .iter()
        .map(|kid| {
            let pem = std::fs::read_to_string(shared.join(format!("{kid}.pem"))).unwrap();
            format!(
                "      - key_id: '{kid}'\n        algorithm: 'RS256'\n        use: 'sig'\n        key: |\n{}",
                block(&pem, 10)
            )
        })
        .collect();
    let client = |id: &str, scopes: &str, audience: &str, lifespan: &str| {
        format!(
            "      - client_id: '{id}'\n        client_name: '{id}'\n        client_secret: '$plaintext${}'\n        public: false\n        authorization_policy: 'one_factor'\n        grant_types: ['client_credentials']\n        response_types: []\n        scopes: [{scopes}]\n        audience: [{audience}]\n        token_endpoint_auth_method: 'client_secret_basic'\n        access_token_signed_response_alg: 'RS256'\n{lifespan}",
            secret(id)
        )
    };
    let audiences = format!("'{resource}', '{OTHER_RESOURCE}'");
    format!(
        "server:\n  address: 'tcp://:{PORT}/'\n  tls:\n    key: '/shared/issuer.key'\n    certificate: '/shared/issuer.pem'\n\
log:\n  level: 'info'\n\
identity_validation:\n  reset_password:\n    jwt_secret: '{}'\n\
authentication_backend:\n  password_reset:\n    disable: true\n  file:\n    path: '/shared/users.yml'\n\
access_control:\n  default_policy: 'one_factor'\n\
session:\n  secret: '{}'\n  cookies:\n    - domain: 'zeesm.test'\n      authelia_url: 'https://issuer.zeesm.test:{PORT}'\n\
storage:\n  encryption_key: '{}'\n  local:\n    path: '/tmp/authelia.sqlite3'\n\
notifier:\n  filesystem:\n    filename: '/tmp/notification.txt'\n\
identity_providers:\n  oidc:\n    hmac_secret: '{}'\n    lifespans:\n      custom:\n        brief:\n          access_token: '5s'\n    jwks:\n{jwks}    clients:\n{}{}{}",
        secrets[0],
        secrets[1],
        secrets[2],
        secrets[3],
        client("assistant", "'read', 'control'", &audiences, ""),
        client("newcomer", "'read'", &format!("'{resource}'"), ""),
        client(
            "brief",
            "'read'",
            &format!("'{resource}'"),
            "        lifespan: 'brief'\n"
        ),
    )
}

#[tokio::test]
#[ignore = "requires tools/validate_mcp_authelia.py: Authelia on another host of a Docker network"]
async fn mcp_http_external_authelia_on_another_host_issues_scoped_audience_bound_rotating_tokens() {
    let mut authelia = Authelia::from_environment();
    let shared = authelia.shared.clone();
    // Authelia requires at least one user; client credentials sign no user in. The digest is
    // of the fixture password "unused-fixture-user" (PBKDF2-SHA256, 100,000 rounds).
    std::fs::write(
        shared.join("users.yml"),
        "users:\n  fixture:\n    displayname: 'Fixture'\n    password: '$pbkdf2-sha256$100000$MGFgqldbkFL821v9wHzyng$FLUI2qOysy6qAKBVl3Hrp8tFfys5O0O9nNApyQOYuhQ'\n    email: 'fixture@zeesm.test'\n",
    )
    .unwrap();
    let w = World::start(false).await;
    let resource = format!("{}/mcp", w.url);
    let secrets: [String; 4] = std::array::from_fn(|_| hex::encode(rand::random::<[u8; 32]>()));
    authelia
        .serve(&configuration(&shared, &resource, &["k1"], &secrets), "k1")
        .await;
    let ca = shared.join("ca.pem");

    // Discovery: the administrator copies the issuer and key-set address into the gateway.
    let discovery: Value = authelia
        .http
        .get(format!("{}/.well-known/openid-configuration", authelia.url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(discovery["issuer"], authelia.url, "{discovery}");
    assert!(
        discovery["grant_types_supported"]
            .as_array()
            .unwrap()
            .contains(&json!("client_credentials")),
        "{discovery}"
    );
    // Issuance: an RFC 9068 access token for the gateway's resource, signed with the first key.
    let token = authelia
        .access("assistant", "read control", &resource)
        .await;
    let first = header(&token);
    assert_eq!(first["typ"], "at+jwt", "{first}");
    assert_eq!(first["alg"], "RS256", "{first}");
    assert_eq!(first["kid"], "k1", "{first}");
    let claims = claims_of(&token);
    assert_eq!(claims["iss"], authelia.url, "{claims}");
    assert_eq!(claims["aud"], json!([resource]), "{claims}");
    // Authelia names the granted scopes in the array claim `scp`, which the gateway reads when
    // the token carries no `scope` string.
    assert_eq!(claims["scp"], json!(["read", "control"]), "{claims}");
    assert!(claims.get("scope").is_none(), "{claims}");
    assert_eq!(claims["sub"], "assistant", "{claims}");
    let subject = claims["sub"].as_str().unwrap().to_owned();
    // A subject the gateway has not enrolled is refused; enrolment needs no restart.
    enrol(&w, &discovery, &ca, &[("unrelated", &["read"])]).await;
    assert_eq!(becomes(&w, &token, 401, 0).await, 401);
    let epoch = w.get("/api/v1/info").await["epoch"].clone();
    enrol(
        &w,
        &discovery,
        &ca,
        &[(subject.as_str(), &["read", "control"])],
    )
    .await;
    assert_eq!(becomes(&w, &token, 200, 0).await, 200);
    assert_eq!(w.get("/api/v1/info").await["epoch"], epoch);
    let metadata: Value = w
        .client
        .get(format!(
            "{}/.well-known/oauth-protected-resource/mcp",
            w.url
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(metadata["authorization_servers"], json!([authelia.url]));
    let (_, component) = w.component().await;
    let receipt = tool(
        &w,
        &token,
        "2026-07-28",
        "execute",
        json!({"request":request("component",&component,"switch.set",json!({"on":true}))}),
    )
    .await;
    let id = receipt["result"]["structuredContent"]["operation_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{receipt}"));
    assert_eq!(w.complete(id).await["status"], "succeeded");

    // Scopes: the issuer grants only the client's scopes, and a token's scopes narrow the
    // subject's grant at the gateway.
    let (status, refused) = authelia
        .token("assistant", "read network.manage", &resource)
        .await;
    assert_eq!(status, 400, "{refused}");
    assert_eq!(refused["error"], "invalid_scope", "{refused}");
    let reader = authelia.access("assistant", "read", &resource).await;
    assert_eq!(claims_of(&reader)["scp"], json!(["read"]));
    let narrowed = tool(
        &w,
        &reader,
        "2026-07-28",
        "execute",
        json!({"request":request("component",&component,"switch.set",json!({"on":false}))}),
    )
    .await;
    assert_eq!(narrowed["result"]["isError"], true, "{narrowed}");
    assert_eq!(
        narrowed["result"]["structuredContent"]["error"]["code"],
        "permission_denied"
    );
    // Audience: the RFC 8707 resource parameter names the gateway as `audience` does; a token
    // for another resource, and one for no audience, are refused.
    let (status, indicated) = authelia
        .request("assistant", &[("scope", "read"), ("resource", &resource)])
        .await;
    assert_eq!(status, 200, "{indicated}");
    let indicated = indicated["access_token"].as_str().unwrap().to_owned();
    assert_eq!(claims_of(&indicated)["aud"], json!([resource]));
    assert_eq!(becomes(&w, &indicated, 200, 0).await, 200);
    let elsewhere = authelia.access("assistant", "read", OTHER_RESOURCE).await;
    assert_eq!(claims_of(&elsewhere)["aud"], json!([OTHER_RESOURCE]));
    assert_eq!(becomes(&w, &elsewhere, 401, 0).await, 401);
    let (status, unaddressed) = authelia.request("assistant", &[("scope", "read")]).await;
    assert_eq!(status, 200, "{unaddressed}");
    let unaddressed = unaddressed["access_token"].as_str().unwrap().to_owned();
    assert!(claims_of(&unaddressed).get("aud").is_none());
    assert_eq!(becomes(&w, &unaddressed, 401, 0).await, 401);
    let (status, unknown) = authelia.token("newcomer", "read", OTHER_RESOURCE).await;
    assert_ne!(status, 200, "{unknown}");
    // Expiry: exact, without grace.
    let brief = authelia.access("brief", "read", &resource).await;
    let expires = claims_of(&brief)["exp"].as_i64().unwrap();
    let short = claims_of(&brief)["sub"].as_str().unwrap().to_owned();
    assert_ne!(short, subject);
    enrol(
        &w,
        &discovery,
        &ca,
        &[
            (subject.as_str(), &["read", "control"]),
            (short.as_str(), &["read"]),
        ],
    )
    .await;
    assert_eq!(becomes(&w, &brief, 200, 0).await, 200);
    while Utc::now().timestamp() <= expires {
        tokio::time::sleep(Wait::from_millis(250)).await;
    }
    assert_eq!(becomes(&w, &brief, 401, 0).await, 401);

    // Rotation: a new first key signs; the gateway fetches it for a token it names and keeps
    // accepting the previous key while the provider still publishes it.
    authelia
        .serve(
            &configuration(&shared, &resource, &["k2", "k1"], &secrets),
            "k2",
        )
        .await;
    let rotated = authelia.access("assistant", "read", &resource).await;
    assert_eq!(header(&rotated)["kid"], "k2");
    assert_eq!(becomes(&w, &rotated, 200, 40).await, 200);
    assert_eq!(becomes(&w, &token, 200, 0).await, 200);
    // Retirement: once the provider publishes only a newer key and the gateway fetched that set,
    // tokens of the retired keys are refused.
    authelia
        .serve(&configuration(&shared, &resource, &["k3"], &secrets), "k3")
        .await;
    let latest = authelia.access("assistant", "read", &resource).await;
    assert_eq!(header(&latest)["kid"], "k3");
    assert_eq!(becomes(&w, &latest, 200, 40).await, 200);
    assert_eq!(becomes(&w, &token, 401, 0).await, 401);
    assert_eq!(becomes(&w, &rotated, 401, 0).await, 401);
}
