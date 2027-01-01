use super::*;

struct Session {
    cookie: String,
    csrf: String,
}
#[track_caller]
fn session_status(status: StatusCode, body: &str) {
    assert_eq!(status, 200, "sign-in failed: {body}");
}
async fn session(response: reqwest::Response) -> Session {
    if response.status() != 200 {
        let status = response.status();
        session_status(status, &response.text().await.unwrap());
        unreachable!();
    }
    let cookie = response.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["principal"], "admin");
    Session {
        cookie,
        csrf: body["csrf_token"].as_str().unwrap().into(),
    }
}
async fn public(w: &World, path: &str, body: Value) -> reqwest::Response {
    w.client
        .post(format!("{}/api/v1/session/{path}", w.url))
        .json(&body)
        .send()
        .await
        .unwrap()
}
async fn status(w: &World) -> reqwest::Response {
    w.client
        .get(format!("{}/api/v1/session/setup", w.url))
        .send()
        .await
        .unwrap()
}
async fn current(w: &World, s: &Session) -> StatusCode {
    w.client
        .get(format!("{}/api/v1/session", w.url))
        .header("cookie", &s.cookie)
        .send()
        .await
        .unwrap()
        .status()
}
async fn change(w: &World, s: &Session, old: &str, new: &str) -> reqwest::Response {
    w.client
        .post(format!("{}/api/v1/session/password/change", w.url))
        .header("cookie", &s.cookie)
        .header("x-csrf-token", &s.csrf)
        .json(&json!({"current_password":old,"new_password":new}))
        .send()
        .await
        .unwrap()
}
fn setup_file(w: &World) -> std::path::PathBuf {
    w.dir.path().join("data").join("setup-code")
}
fn read_code(w: &World) -> String {
    use std::os::unix::fs::PermissionsExt;
    let path = setup_file(w);
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let code = std::fs::read_to_string(path).unwrap().trim().to_owned();
    assert_eq!(code.len(), 14);
    assert!(
        code.split('-')
            .all(|part| part.len() == 4 && part.bytes().all(|b| b.is_ascii_alphanumeric()))
    );
    code
}
fn stored_bytes_contain(dir: &std::path::Path, needle: &[u8]) -> bool {
    std::fs::read_dir(dir).unwrap().flatten().any(|entry| {
        let path = entry.path();
        if path.is_dir() {
            return stored_bytes_contain(&path, needle);
        }
        std::fs::read(&path).is_ok_and(|bytes| bytes.windows(needle.len()).any(|w| w == needle))
    })
}

#[tokio::test]
async fn browser_sign_in_uses_a_setup_code_then_a_password_with_local_recovery() {
    let mut w = World::start(false).await;
    // Without the web UI there is no browser sign-in and no setup code.
    assert_eq!(status(&w).await.status(), 404);
    assert!(!setup_file(&w).exists());

    let socket = w.dir.path().join("api.sock");
    let mut config: zeesm::config::Config =
        toml::from_str(&std::fs::read_to_string(&w.config).unwrap()).unwrap();
    config.ui.enabled = true;
    config.ui.assets_dir = super::ui_package_tests::package(&w);
    config.api.unix_socket = socket.clone();
    config.api.administrator_uid = unsafe { libc::geteuid() };
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.restart().await;

    let first = read_code(&w);
    let state: Value = status(&w).await.json().await.unwrap();
    assert_eq!(state["password_set"], false);
    assert_eq!(state["setup_code_active"], true);
    assert_eq!(
        state["setup_code_required"], false,
        "a first local visit needs no code"
    );
    assert!(state.get("setup_code").is_none());
    assert_eq!(read_code(&w), first, "status must not replace the code");

    let password = "correct horse battery";
    let wrong = public(
        &w,
        "setup",
        json!({"setup_code":"AAAA-AAAA-AAAA","password":password}),
    )
    .await;
    assert_eq!(wrong.status(), 401);
    let weak = public(&w, "setup", json!({"setup_code":first,"password":"short"})).await;
    assert_eq!(weak.status(), 422);
    let cross = w
        .client
        .post(format!("{}/api/v1/session/setup", w.url))
        .header("origin", "http://attacker.example")
        .json(&json!({"setup_code":first,"password":password}))
        .send()
        .await
        .unwrap();
    assert_eq!(cross.status(), 403);

    // Input is case- and separator-insensitive.
    let typed = first.replace('-', " ").to_lowercase();
    let a =
        session(public(&w, "setup", json!({"setup_code":typed,"password":password})).await).await;
    assert_eq!(current(&w, &a).await, 200);
    let inventory = w
        .client
        .get(format!("{}/api/v1/resources", w.url))
        .header("cookie", &a.cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(inventory.status(), 200);
    assert!(!setup_file(&w).exists(), "a claimed code is deleted");
    assert_eq!(
        public(
            &w,
            "setup",
            json!({"setup_code":first,"password":"another password"})
        )
        .await
        .status(),
        401,
        "a setup code works once"
    );

    // The password survives restart; no new code appears once it exists.
    w.restart().await;
    assert!(!setup_file(&w).exists());
    let state: Value = status(&w).await.json().await.unwrap();
    assert_eq!(state["password_set"], true);
    assert_eq!(state["setup_code_active"], false);
    // Each failure below spends the per-source budget (five a minute).
    let a = session(public(&w, "password", json!({"password":password})).await).await;
    let b = session(public(&w, "password", json!({"password":password})).await).await;
    assert!(!stored_bytes_contain(
        &w.dir.path().join("data"),
        password.as_bytes()
    ));

    // A change needs the current password and CSRF, keeps this browser signed in
    // and ends other password sessions. The API token is independent.
    let replacement = "a different long passphrase";
    let no_csrf = w
        .client
        .post(format!("{}/api/v1/session/password/change", w.url))
        .header("cookie", &a.cookie)
        .json(&json!({"current_password":password,"new_password":replacement}))
        .send()
        .await
        .unwrap();
    assert_eq!(no_csrf.status(), 403);
    assert_eq!(
        change(&w, &a, "not the password", replacement)
            .await
            .status(),
        401
    );
    let a = session(change(&w, &a, password, replacement).await).await;
    assert_eq!(current(&w, &a).await, 200);
    assert_eq!(current(&w, &b).await, 401);
    assert_eq!(
        public(&w, "password", json!({"password":password}))
            .await
            .status(),
        401
    );
    let token = w
        .client
        .get(format!("{}/api/v1/resources", w.url))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap();
    assert_eq!(token.status(), 200);
    let operations: Value = w
        .client
        .get(format!("{}/api/v1/operations?limit=250", w.url))
        .bearer_auth(&w.token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let audit = operations["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|o| {
            o["action"]
                .as_str()
                .is_some_and(|a| a.starts_with("browser_password."))
        })
        .count();
    assert_eq!(audit, 2);
    assert!(!operations.to_string().contains(replacement));

    // Lockout recovery through the local administrator socket.
    let output = Command::new(env!("CARGO_BIN_EXE_zeesm"))
        .args(["admin", "--socket"])
        .arg(&socket)
        .arg("setup-code")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let issued: Value = serde_json::from_slice(&output.stdout).unwrap();
    let recovery = issued["setup_code"].as_str().unwrap().to_owned();
    assert_eq!(read_code(&w), recovery);
    assert!(issued["expires_at"].is_string());
    assert_eq!(
        w.client
            .post(format!("{}/api/v1/credentials/setup-code", w.url))
            .bearer_auth(&w.token)
            .send()
            .await
            .unwrap()
            .status(),
        403,
        "TCP clients cannot issue setup codes"
    );
    let state: Value = status(&w).await.json().await.unwrap();
    assert_eq!(state["setup_code_active"], true);
    let recovered = "recovered long passphrase";
    let c = session(
        public(
            &w,
            "setup",
            json!({"setup_code":recovery,"password":recovered}),
        )
        .await,
    )
    .await;
    assert_eq!(current(&w, &c).await, 200);
    assert_eq!(current(&w, &a).await, 401, "recovery ends old sessions");
    assert!(!setup_file(&w).exists());

    // The shared failure budget limits guessing, including correct guesses after it.
    let mut limited = false;
    for _ in 0..6 {
        let response = public(&w, "password", json!({"password":"guess guess guess"})).await;
        if response.status() == 429 {
            limited = true;
            break;
        }
        assert_eq!(response.status(), 401);
    }
    assert!(limited);
    assert_eq!(
        public(&w, "password", json!({"password":recovered}))
            .await
            .status(),
        429
    );
}

#[tokio::test]
async fn browser_open_access_is_an_owner_choice_made_with_the_setup_code() {
    let mut w = World::start(false).await;
    let mut config: zeesm::config::Config =
        toml::from_str(&std::fs::read_to_string(&w.config).unwrap()).unwrap();
    config.ui.enabled = true;
    config.ui.assets_dir = super::ui_package_tests::package(&w);
    std::fs::write(&w.config, toml::to_string(&config).unwrap()).unwrap();
    w.restart().await;
    let code = read_code(&w);
    assert_eq!(
        public(&w, "open", json!({})).await.status(),
        401,
        "open access needs the owner's choice"
    );
    let both = public(
        &w,
        "setup",
        json!({"setup_code":code,"password":"a long password","open_access":true}),
    )
    .await;
    assert_eq!(both.status(), 422);
    let neither = public(&w, "setup", json!({"setup_code":code})).await;
    assert_eq!(neither.status(), 422);
    // A page from a DNS name re-pointed at the gateway (DNS rebinding) passes the Origin
    // check under that name from a local address; its first choice still needs the code.
    let port = w.url.rsplit(':').next().unwrap().to_owned();
    let rebound = format!("rebound.example:{port}");
    let state: Value = w
        .client
        .get(format!("{}/api/v1/session/setup", w.url))
        .header("host", &rebound)
        .header("origin", format!("http://{rebound}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(state["setup_code_required"], true, "{state}");
    let taken = w
        .client
        .post(format!("{}/api/v1/session/setup", w.url))
        .header("host", &rebound)
        .header("origin", format!("http://{rebound}"))
        .json(&json!({"password":"rebound page password"}))
        .send()
        .await
        .unwrap();
    assert_eq!(taken.status(), 401);
    assert_eq!(
        status(&w).await.json::<Value>().await.unwrap()["password_set"],
        false
    );
    // A first choice from the local network needs no code and works once.
    let first = session(public(&w, "setup", json!({"open_access":true})).await).await;
    assert!(!setup_file(&w).exists());
    let state: Value = status(&w).await.json().await.unwrap();
    assert_eq!(state["open_access"], true);
    assert_eq!(state["password_set"], false);
    assert_eq!(state["setup_code_required"], true);
    assert_eq!(
        public(&w, "setup", json!({"password":"taking over now"}))
            .await
            .status(),
        401,
        "only the first choice is code-free"
    );
    assert_eq!(
        public(&w, "setup", json!({"setup_code":code,"open_access":true}))
            .await
            .status(),
        401,
        "the first-start code ends with the first choice"
    );

    // Open access survives restart and creates no setup code.
    w.restart().await;
    assert!(!setup_file(&w).exists());
    let open = session(public(&w, "open", json!({})).await).await;
    assert_eq!(current(&w, &open).await, 200);
    assert_eq!(current(&w, &first).await, 401, "sessions end at restart");

    // The administrator turns password sign-in on without a current password.
    let protected = "garage door sensors";
    let response = w
        .client
        .post(format!("{}/api/v1/session/password/change", w.url))
        .header("cookie", &open.cookie)
        .header("x-csrf-token", &open.csrf)
        .json(&json!({"new_password":protected}))
        .send()
        .await
        .unwrap();
    let signed = session(response).await;
    assert_eq!(current(&w, &signed).await, 200);
    assert_eq!(public(&w, "open", json!({})).await.status(), 401);
    assert_eq!(current(&w, &open).await, 401);

    // Turning it off again requires the current password.
    assert_eq!(
        change_open(&w, &signed, None).await.status(),
        401,
        "missing current password"
    );
    let reopened = session(change_open(&w, &signed, Some(protected)).await).await;
    assert_eq!(current(&w, &reopened).await, 200);
    let state: Value = status(&w).await.json().await.unwrap();
    assert_eq!(state["open_access"], true);
    assert_eq!(
        public(&w, "password", json!({"password":protected}))
            .await
            .status(),
        401
    );
}
async fn change_open(w: &World, s: &Session, current: Option<&str>) -> reqwest::Response {
    let mut body = json!({"open_access":true});
    if let Some(current) = current {
        body["current_password"] = json!(current);
    }
    w.client
        .post(format!("{}/api/v1/session/password/change", w.url))
        .header("cookie", &s.cookie)
        .header("x-csrf-token", &s.csrf)
        .json(&body)
        .send()
        .await
        .unwrap()
}
