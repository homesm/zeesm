//! Updates from a channel on a local HTTPS server, with the program the machine starts in a
//! folder of its own and a small launcher for the newer version.
use super::*;
use rustls::pki_types::pem::PemObject;
use std::{
    collections::BTreeMap,
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::{Arc, Mutex},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const NEW: &str = "99.0.0";
const BUILD: &str = "0123456789abcdef0123456789abcdef01234567";

struct Setup {
    w: World,
    /// What the server gives at each path.
    files: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    address: String,
    server: tokio::task::JoinHandle<()>,
    /// Where the program the machine starts lies; on the file system of the test program.
    _entry: TempDir,
}
impl Drop for Setup {
    fn drop(&mut self) {
        self.server.abort();
    }
}
/// The launcher of the newer version: it says the version and else runs the test program.
fn launcher(version: &str, validates: bool) -> String {
    let validate = if validates {
        ""
    } else {
        "validate) echo 'unknown setting' >&2; exit 1;;"
    };
    format!(
        "#!/bin/sh\ncase \"$1\" in\n--version) echo 'zeesm {version}'; exit;;\n{validate}\nserve) echo run >> \"$0.runs\";;\nesac\nexec {:?} \"$@\"\n",
        env!("CARGO_BIN_EXE_zeesm")
    )
}
fn archive(program: &str) -> Vec<u8> {
    let mut tar = tar::Builder::new(Vec::new());
    for (path, bytes, mode) in [
        ("zeesm-99/bin/zeesm", program, 0o755),
        ("zeesm-99/ui/zeesm-ui.json", "{}", 0o644),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(mode);
        header.set_cksum();
        tar.append_data(&mut header, path, bytes.as_bytes())
            .unwrap();
    }
    zstd::encode_all(tar.into_inner().unwrap().as_slice(), 3).unwrap()
}
fn platform() -> String {
    let machine = std::env::consts::ARCH;
    let library = if cfg!(target_env = "musl") {
        "musl"
    } else {
        "gnu"
    };
    format!("{machine}-linux-{library}")
}
async fn answer(
    socket: tokio::net::TcpStream,
    tls: tokio_rustls::TlsAcceptor,
    files: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
) -> std::io::Result<()> {
    let mut stream = tls.accept(socket).await?;
    let mut request = vec![];
    while !request.ends_with(b"\r\n\r\n") {
        request.push(stream.read_u8().await?);
    }
    let request = String::from_utf8(request).unwrap();
    let path = request.split(' ').nth(1).unwrap();
    let file = files.lock().unwrap().get(path).cloned();
    let (status, body) = match file {
        Some(file) => ("200 OK", file),
        None => ("404 Not Found", vec![]),
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(&body).await?;
    stream.shutdown().await
}
impl Setup {
    /// A gateway whose program was installed as `installed_as` says.
    async fn new(installed_as: Option<&str>) -> Self {
        let mut w = World::start(false).await;
        w.daemon.take();
        let tls = certificate(w.dir.path());
        let certificates = rustls::pki_types::CertificateDer::pem_slice_iter(&tls.0)
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            certificates,
            rustls::pki_types::PrivateKeyDer::from_pem_slice(&tls.1).unwrap(),
        )
        .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("https://{}", listener.local_addr().unwrap());
        let files = Arc::new(Mutex::new(BTreeMap::new()));
        let server = tokio::spawn({
            let files = files.clone();
            async move {
                while let Ok((socket, _)) = listener.accept().await {
                    tokio::spawn(answer(socket, acceptor.clone(), files.clone()));
                }
            }
        });
        let built = Path::new(env!("CARGO_BIN_EXE_zeesm"));
        let entry = TempDir::new_in(built.parent().unwrap()).unwrap();
        std::fs::hard_link(built, entry.path().join("zeesm")).unwrap();
        if let Some(word) = installed_as {
            std::fs::write(entry.path().join("installed-as"), word).unwrap();
        }
        w.program = Some((
            entry.path().join("zeesm"),
            vec![
                "--updates".into(),
                address.clone(),
                "--extra-roots".into(),
                w.dir.path().join("updates.pem").to_string_lossy().into(),
            ],
        ));
        let mut setup = Self {
            w,
            files,
            address,
            server,
            _entry: entry,
        };
        setup.w.restart().await;
        setup
    }
    fn serve(&self, path: &str, bytes: &[u8]) {
        self.files.lock().unwrap().insert(path.into(), bytes.into());
    }
    /// Offer `archive` on a channel, as its file says it is.
    fn offer(&self, channel: &str, version: &str, archive: &[u8]) {
        use sha2::Digest;
        let path = format!("/files/{version}.tar.zst");
        let document = json!({
            "kind": "channel", "channel": channel, "version": version, "build": BUILD,
            "made": 1_790_000_000, "released": 1_790_000_000, "issued": 1_790_000_000,
            "notes": format!("https://example.org/{version}"), "changes": "- Something new",
            "files": [{
                "platform": platform(), "url": format!("{}{path}", self.address),
                "sha512": hex::encode(sha2::Sha512::digest(archive)), "size": archive.len(),
            }],
        });
        self.serve(&path, archive);
        self.serve(
            &format!("/{channel}.json"),
            &serde_json::to_vec(&document).unwrap(),
        );
    }
    async fn call(&self, method: reqwest::Method, path: &str, body: Value) -> (u16, Value) {
        let response = self
            .w
            .client
            .request(method, format!("{}/api/v1/update{path}", self.w.url))
            .bearer_auth(&self.w.token)
            .json(&body)
            .send()
            .await
            .unwrap();
        (
            response.status().as_u16(),
            response.json().await.unwrap_or_default(),
        )
    }
    async fn view(&self) -> Value {
        self.call(reqwest::Method::GET, "", Value::Null).await.1
    }
    async fn check(&self) -> Value {
        let (status, view) = self.call(reqwest::Method::POST, "/check", json!({})).await;
        assert_eq!(status, 200, "{view}");
        view
    }
    async fn install(&self) -> (u16, Value) {
        self.call(
            reqwest::Method::POST,
            "/install",
            json!({"version": NEW, "build": BUILD}),
        )
        .await
    }
    /// The gateway's answer once an install has ended, over its restart.
    async fn ended(&self) -> Value {
        for _ in 0..300 {
            let answer = self
                .w
                .client
                .get(format!("{}/api/v1/update", self.w.url))
                .bearer_auth(&self.w.token)
                .send()
                .await;
            if let Ok(answer) = answer
                && answer.status() == 200
                && let Ok(view) = answer.json::<Value>().await
                && view["install"].is_null()
            {
                return view;
            }
            tokio::time::sleep(Wait::from_millis(100)).await;
        }
        panic!("the install did not end");
    }
    fn data(&self) -> PathBuf {
        self.w.dir.path().join("data")
    }
    fn program(&self) -> PathBuf {
        self.data()
            .join(format!("versions/{NEW}-{}/bin/zeesm", &BUILD[..12]))
    }
    /// How often the newer version served.
    fn runs(&self) -> usize {
        let path = format!("{}.runs", self.program().display());
        std::fs::read_to_string(path).map_or(0, |runs| runs.lines().count())
    }
    fn stop(&mut self) {
        self.w.daemon.take();
    }
    fn rollback(&self, fault: Option<&str>) -> std::process::Output {
        let mut command = Command::new(&self.w.program.as_ref().unwrap().0);
        command
            .args(["release", "rollback", "--config"])
            .arg(&self.w.config);
        if let Some(point) = fault {
            command.env("ZEESM_TEST_FAULT", point);
        }
        command.output().unwrap()
    }
}
/// The certificate and key of the update server, and the certificate as `updates.pem`.
fn certificate(directory: &Path) -> (Vec<u8>, Vec<u8>) {
    let (certificate, key) = (directory.join("updates.pem"), directory.join("updates.key"));
    let made = Command::new("openssl")
        .args(["req", "-x509", "-newkey", "ec", "-pkeyopt"])
        .args(["ec_paramgen_curve:P-256", "-nodes", "-days", "1"])
        .args(["-subj", "/CN=updates.test", "-addext"])
        .args(["subjectAltName=IP:127.0.0.1", "-addext"])
        .args(["basicConstraints=critical,CA:FALSE", "-keyout"])
        .arg(&key)
        .arg("-out")
        .arg(&certificate)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(made.success());
    (
        std::fs::read(certificate).unwrap(),
        std::fs::read(key).unwrap(),
    )
}

#[tokio::test]
async fn an_update_is_installed_in_place_and_an_administrator_can_go_back() {
    let mut s = Setup::new(Some("archive")).await;
    let view = s.check().await;
    assert_eq!(view["problem"]["code"], "nothing", "{view}");
    assert_eq!(view["installed"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        (&view["installed_as"], &view["channel"]),
        (&json!("archive"), &json!("stable"))
    );

    // Another channel is looked at as soon as it is chosen, and stays chosen.
    let program = archive(&launcher(NEW, true));
    s.offer("beta", NEW, &program);
    let (status, view) = s
        .call(reqwest::Method::PATCH, "", json!({"channel": "beta"}))
        .await;
    assert_eq!(status, 200, "{view}");
    assert_eq!(view["problem"], Value::Null);
    assert_eq!(view["available"]["version"], NEW);
    assert_eq!(view["available"]["changes"], "- Something new");
    assert_eq!(view["available"]["bytes"], program.len());
    let (status, _) = s
        .call(reqwest::Method::PATCH, "", json!({"channel": "nightly"}))
        .await;
    assert_eq!(status, 422);

    let process = s.w.daemon.as_ref().unwrap().0.id();
    let (status, view) = s.install().await;
    assert_eq!(status, 202, "{view}");
    assert_eq!(view["install"]["version"], NEW);
    let (status, refused) = s.install().await;
    assert_eq!(
        (status, &refused["code"]),
        (409, &json!("update_in_progress"))
    );
    let view = s.ended().await;
    assert_eq!(view["last"]["outcome"], "installed", "{view}");
    assert_eq!(view["last"]["version"], NEW);
    assert_eq!(view["previous"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        (&view["installed_as"], &view["channel"]),
        (&json!("archive"), &json!("beta"))
    );
    assert_eq!(s.runs(), 1);
    // The service manager or container that started zeesm sees no end of it.
    assert_eq!(s.w.daemon.as_ref().unwrap().0.id(), process);
    assert!(s.w.daemon.as_mut().unwrap().0.try_wait().unwrap().is_none());
    let health = s.w.get("/api/v1/health").await;
    assert_eq!(health["networks"][0]["id"], NETWORK);

    // It runs at every start of the program the machine starts.
    s.w.restart().await;
    assert_eq!(s.runs(), 2);

    let refused = s.rollback(None);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("stop it first"));
    s.stop();
    // The newer version changed the database so that the earlier one cannot open it.
    let database = rusqlite::Connection::open(s.data().join("zeesm.sqlite")).unwrap();
    let schema: i64 = database
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    database.pragma_update(None, "user_version", 1000).unwrap();
    drop(database);
    // Cut off after the data was put back: the same command finishes it.
    assert!(!s.rollback(Some("update.returned")).status.success());
    let database = rusqlite::Connection::open(s.data().join("zeesm.sqlite")).unwrap();
    database.pragma_update(None, "user_version", 1000).unwrap();
    drop(database);
    let returned = s.rollback(None);
    assert!(
        returned.status.success(),
        "{}",
        String::from_utf8_lossy(&returned.stderr)
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&returned.stdout).unwrap(),
        json!({"version": env!("CARGO_PKG_VERSION"), "data_restored": true})
    );
    let database = rusqlite::Connection::open(s.data().join("zeesm.sqlite")).unwrap();
    let restored: i64 = database
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(restored, schema);
    drop(database);
    assert!(!s.program().exists());
    s.w.restart().await;
    let view = s.check().await;
    assert_eq!(
        (&view["previous"], &view["last"], &view["channel"]),
        (&Value::Null, &Value::Null, &json!("beta"))
    );
    assert_eq!(view["available"]["version"], NEW, "offered again");
}

#[tokio::test]
async fn a_release_that_does_not_fit_changes_nothing_and_says_why() {
    let s = Setup::new(Some("archive")).await;
    let good = archive(&launcher(NEW, true));
    s.offer("stable", NEW, &good);
    s.check().await;
    let document = s.files.lock().unwrap()["/stable.json"].clone();
    let file = format!("/files/{NEW}.tar.zst");
    for case in [
        "download",
        "damaged",
        "changed",
        "cannot_run",
        "configuration",
    ] {
        s.serve("/stable.json", &document);
        s.serve(&file, &good);
        match case {
            "download" => {
                s.files.lock().unwrap().remove(&file);
            }
            "damaged" => s.serve(&file, &archive("another program")),
            "changed" => s.offer("stable", "99.0.1", &good),
            "cannot_run" => s.offer("stable", NEW, &archive(&launcher("98.0.0", true))),
            _ => s.offer("stable", NEW, &archive(&launcher(NEW, false))),
        }
        let (status, view) = s.install().await;
        assert_eq!(status, 202, "{case}: {view}");
        let view = s.ended().await;
        assert_eq!(view["last"]["outcome"], "failed", "{case}: {view}");
        assert_eq!(view["last"]["reason"], case, "{view}");
        assert!(view["last"]["detail"].as_str().unwrap().len() > 10);
        assert!(!s.data().join(format!("versions/{NEW}")).exists());
        let left = std::fs::read_dir(s.data().join("update")).unwrap();
        let left: Vec<_> = left.map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(left, ["state.json"], "{case}");
        // The offer stays, so that the administrator can try again.
        assert_eq!(view["available"]["version"], NEW);
    }
    assert_eq!(
        s.w.get("/api/v1/health").await["networks"][0]["state"],
        "ready"
    );
    let (status, refused) = s
        .call(
            reqwest::Method::POST,
            "/install",
            json!({"version": "99.0.1", "build": BUILD}),
        )
        .await;
    assert_eq!((status, &refused["code"]), (409, &json!("update_changed")));
}

#[tokio::test]
async fn an_install_that_is_cut_off_leaves_one_whole_version() {
    for (point, runs) in [("update.saved", 0), ("update.installed", 1)] {
        let mut s = Setup::new(Some("image")).await;
        s.offer("stable", NEW, &archive(&launcher(NEW, true)));
        s.w.env = vec![("ZEESM_TEST_FAULT".into(), point.into())];
        s.w.restart().await;
        s.check().await;
        assert_eq!(s.install().await.0, 202);
        let daemon = &mut s.w.daemon.as_mut().unwrap().0;
        let mut ended = None;
        for _ in 0..300 {
            ended = daemon.try_wait().unwrap();
            if ended.is_some() {
                break;
            }
            tokio::time::sleep(Wait::from_millis(100)).await;
        }
        assert!(!ended.unwrap().success());
        s.w.env.clear();
        s.w.restart().await;
        assert_eq!(s.runs(), runs, "{point}");
        assert_eq!(s.program().exists(), runs == 1);
        let view = s.ended().await;
        assert_eq!(view["last"].is_null(), runs == 0, "{view}");
    }
}

#[tokio::test]
async fn a_version_the_machine_cannot_start_leaves_the_installed_program_running() {
    let mut s = Setup::new(Some("debian")).await;
    s.offer("stable", NEW, &archive(&launcher(NEW, true)));
    s.check().await;
    assert_eq!(s.install().await.0, 202);
    assert_eq!(s.ended().await["last"]["outcome"], "installed");
    s.stop();
    std::fs::set_permissions(s.program(), std::fs::Permissions::from_mode(0o600)).unwrap();
    s.w.restart().await;
    let view = s.ended().await;
    assert_eq!(view["last"]["reason"], "not_started", "{view}");
    assert_eq!(view["previous"], Value::Null);
    assert!(!s.program().exists());
}

#[tokio::test]
async fn zeesm_looks_by_itself_until_an_administrator_turns_that_off() {
    let mut s = Setup::new(Some("archive")).await;
    s.offer("stable", NEW, &archive(&launcher(NEW, true)));
    s.w.env
        .push(("ZEESM_TEST_UPDATE_LOOK_SECONDS".into(), "1".into()));
    s.w.restart().await;
    let mut view = s.view().await;
    assert_eq!(view["automatic_checks"], true);
    for _ in 0..100 {
        if !view["checked_at"].is_null() {
            break;
        }
        tokio::time::sleep(Wait::from_millis(100)).await;
        view = s.view().await;
    }
    assert_eq!(view["available"]["version"], NEW, "{view}");

    // Turned off: neither now nor after the next start, and the channel stays as it was.
    let set = |on: bool| json!({"automatic_checks": on});
    let (status, view) = s.call(reqwest::Method::PATCH, "", set(false)).await;
    assert_eq!(
        (status, &view["automatic_checks"], &view["channel"]),
        (200, &json!(false), &json!("stable"))
    );
    s.w.restart().await;
    tokio::time::sleep(Wait::from_secs(4)).await;
    let view = s.view().await;
    assert_eq!(
        (&view["automatic_checks"], &view["checked_at"]),
        (&json!(false), &Value::Null)
    );
    // An administrator can still ask.
    assert_eq!(s.check().await["available"]["version"], NEW);

    // Turned on again, zeesm looks at once.
    s.w.restart().await;
    let (status, view) = s.call(reqwest::Method::PATCH, "", set(true)).await;
    assert_eq!((status, &view["automatic_checks"]), (200, &json!(true)));
    assert_eq!(view["available"]["version"], NEW, "{view}");
    for nothing in [json!({}), json!({"automatic_checks": "no"})] {
        let (status, _) = s.call(reqwest::Method::PATCH, "", nothing).await;
        assert_eq!(status, 422);
    }
}

#[tokio::test]
async fn only_administrators_and_only_an_installed_program_update() {
    let mut s = Setup::new(None).await;
    s.offer("stable", NEW, &archive(&launcher(NEW, true)));
    let view = s.check().await;
    assert_eq!(
        (&view["installed_as"], &view["installs_itself"]),
        (&json!("unknown"), &json!(false))
    );
    // It is told all the same, so that the person who installed it knows.
    assert_eq!(view["available"]["version"], NEW);
    let (status, refused) = s.install().await;
    assert_eq!(
        (status, &refused["code"]),
        (409, &json!("update_unsupported"))
    );

    let scopes = ["read", "network.manage", "configuration.manage"];
    let token = s.w.grant("manager", &scopes, &[]).await;
    let administrator = std::mem::replace(&mut s.w.token, token);
    for (method, path) in [
        (reqwest::Method::GET, ""),
        (reqwest::Method::PATCH, ""),
        (reqwest::Method::POST, "/check"),
        (reqwest::Method::POST, "/install"),
    ] {
        let (status, refused) = s.call(method, path, json!({"channel": "dev"})).await;
        assert_eq!(
            (status, &refused["code"]),
            (403, &json!("permission_denied")),
            "{path}"
        );
    }
    s.w.token = administrator;
    assert_eq!(s.check().await["channel"], "stable");
}
