use super::*;
use rusqlite::Connection;

async fn rejected(w: &World, radio: &tokio::net::TcpListener, broker: &tokio::net::TcpListener) {
    let path = w.dir.path().join("data/zeesm.sqlite");
    let before = std::fs::read(&path).unwrap();
    let config = std::fs::read(&w.config).unwrap();
    let output = tokio::time::timeout(
        Wait::from_secs(3),
        tokio::process::Command::new(env!("CARGO_BIN_EXE_zeesm"))
            .args(["serve", "--config"])
            .arg(&w.config)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("startup stalled on a local input")
    .unwrap();
    assert!(
        !output.status.success(),
        "invalid configuration was started"
    );
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(!errors.contains("API ready"), "{errors}");
    assert!(!errors.contains("SECRET_MARKER"), "{errors}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "failed preparation changed the database"
    );
    assert_eq!(std::fs::read(&w.config).unwrap(), config);
    assert!(
        tokio::time::timeout(Wait::from_millis(25), radio.accept())
            .await
            .is_err(),
        "radio was contacted"
    );
    assert!(
        tokio::time::timeout(Wait::from_millis(25), broker.accept())
            .await
            .is_err(),
        "broker was contacted"
    );
}
fn freeze(w: &mut World) {
    w.daemon.take();
    Connection::open(w.dir.path().join("data/zeesm.sqlite"))
        .unwrap()
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
}

#[cfg(feature = "mqtt")]
#[tokio::test]
async fn startup_preparation_cancelled_unpolled_mqtt_owner_releases_its_children() {
    use tokio::io::AsyncReadExt;
    let mut w = World::start(false).await;
    let (_, component) = w.component().await;
    let broker = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config: zeesm::config::Config =
        toml::from_str(&std::fs::read_to_string(&w.config).unwrap()).unwrap();
    config.mqtt.enabled = true;
    config.mqtt.broker = broker.local_addr().unwrap().to_string();
    freeze(&mut w);
    let prepared = zeesm::mqtt::Prepared::new(config.clone()).unwrap();
    let app = zeesm::app::App::start(config).await.unwrap();
    // The current-thread runtime does not poll this new owner before abort().
    // Its captured guard must own the children even at that boundary.
    let task = prepared.start(app.clone());
    task.abort();
    let _ = task.await;
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
    if let Ok(Ok((mut stream, _))) =
        tokio::time::timeout(Wait::from_millis(100), broker.accept()).await
    {
        let mut bytes = vec![];
        tokio::time::timeout(Wait::from_millis(500), stream.read_to_end(&mut bytes))
            .await
            .expect("cancelled connector left a broker worker running")
            .unwrap();
    }
    // The shared core and coordinator remain usable after connector cancellation.
    for _ in 0..100 {
        let health = app
            .call(
                "admin",
                zeesm::app::Action::Query {
                    collection: "health".into(),
                    id: None,
                    limit: 1,
                    cursor: None,
                },
            )
            .await
            .unwrap();
        if health["networks"][0]["state"] == "ready" {
            break;
        }
        tokio::time::sleep(Wait::from_millis(25)).await;
    }
    let operation: zeesm::model::OperationRequest = serde_json::from_value(request(
        "component",
        &component,
        "switch.set",
        json!({"on":true}),
    ))
    .unwrap();
    let accepted = app
        .call("admin", zeesm::app::Action::Submit(operation))
        .await
        .unwrap();
    let id = accepted["operation_id"].as_str().unwrap().to_owned();
    let mut succeeded = false;
    for _ in 0..100 {
        let value = app
            .call(
                "admin",
                zeesm::app::Action::Query {
                    collection: "operations".into(),
                    id: Some(id.clone()),
                    limit: 1,
                    cursor: None,
                },
            )
            .await
            .unwrap();
        if value["status"] == "succeeded" {
            succeeded = true;
            break;
        }
        tokio::time::sleep(Wait::from_millis(25)).await;
    }
    assert!(succeeded, "connector cancellation interrupted the core");
    app.begin_shutdown();
    app.shutdown().await.unwrap();
}
fn write(w: &World, config: &zeesm::config::Config) {
    std::fs::write(&w.config, toml::to_string(config).unwrap()).unwrap();
}
#[cfg(unix)]
fn fifo(path: &std::path::Path) {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
}

#[tokio::test]
async fn startup_preparation_rejects_local_inputs_before_history_or_external_connections() {
    let mut w = World::start(false).await;
    let (resource, component) = w.component().await;
    let initial = w.get("/api/v1/configuration").await;
    let original = std::fs::read_to_string(&w.config).unwrap();
    freeze(&mut w);
    let radio = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let broker = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config: zeesm::config::Config = toml::from_str(&original).unwrap();
    config.networks[0].transport = format!("tcp:{}", radio.local_addr().unwrap());
    config.mqtt.broker = broker.local_addr().unwrap().to_string();
    let invalid = w.dir.path().join("invalid-input");
    std::fs::write(&invalid, "SECRET_MARKER").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&invalid, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let directory = w.dir.path().join("assets");
    std::fs::create_dir(&directory).unwrap();
    let mut candidates = vec![];
    let mut c = config.clone();
    c.api.tls = Some(zeesm::config::Tls {
        certificate_file: invalid.clone(),
        private_key_file: invalid.clone(),
    });
    candidates.push(c);
    let mut c = config.clone();
    c.api.token_file = Some(directory.clone());
    candidates.push(c);
    let mut c = config.clone();
    c.development_catalog = Some(invalid.clone());
    candidates.push(c);
    #[cfg(feature = "ui")]
    {
        let mut c = config.clone();
        c.ui.enabled = true;
        c.ui.assets_dir = directory.clone();
        candidates.push(c);
    }
    #[cfg(feature = "mqtt")]
    {
        let mut c = config.clone();
        c.mqtt.enabled = true;
        c.mqtt.username = Some("fixture".into());
        c.mqtt.password_file = Some(w.dir.path().join("missing-password"));
        candidates.push(c);
        let mut c = config.clone();
        c.mqtt.enabled = true;
        c.mqtt.tls = Some(zeesm::config::BrokerTls {
            ca_file: invalid.clone(),
            client_identity: None,
        });
        candidates.push(c);
    }
    #[cfg(unix)]
    {
        let pipe = w.dir.path().join("input-fifo");
        fifo(&pipe);
        let mut c = config.clone();
        c.api.token_file = Some(pipe.clone());
        candidates.push(c);
        let mut c = config.clone();
        c.development_catalog = Some(pipe.clone());
        candidates.push(c);
        let mut c = config.clone();
        c.api.tls = Some(zeesm::config::Tls {
            certificate_file: pipe.clone(),
            private_key_file: invalid.clone(),
        });
        candidates.push(c);
        let mut c = config.clone();
        c.api.unix_socket = invalid.clone();
        candidates.push(c);
        #[cfg(feature = "mqtt")]
        {
            let mut c = config.clone();
            c.mqtt.enabled = true;
            c.mqtt.username = Some("fixture".into());
            c.mqtt.password_file = Some(pipe.clone());
            candidates.push(c);
            let mut c = config.clone();
            c.mqtt.enabled = true;
            c.mqtt.tls = Some(zeesm::config::BrokerTls {
                ca_file: pipe,
                client_identity: None,
            });
            candidates.push(c);
        }
    }
    for config in candidates {
        write(&w, &config);
        rejected(&w, &radio, &broker).await;
    }
    #[cfg(feature = "ui")]
    {
        let mut c = config.clone();
        c.ui.enabled = true;
        c.ui.assets_dir = directory.clone();
        for bytes in [vec![], vec![b'x'; 65537]] {
            std::fs::write(directory.join("index.html"), bytes).unwrap();
            write(&w, &c);
            rejected(&w, &radio, &broker).await;
        }
        #[cfg(unix)]
        {
            std::fs::remove_file(directory.join("index.html")).unwrap();
            fifo(&directory.join("index.html"));
            write(&w, &c);
            rejected(&w, &radio, &broker).await;
        }
    }
    std::fs::write(&w.config, &original).unwrap();
    w.restart().await;
    assert_eq!(w.get("/api/v1/configuration").await, initial);
    assert_eq!(w.component().await, (resource, component.clone()));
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
}

#[cfg(unix)]
#[tokio::test]
async fn startup_preparation_releases_bound_listeners_when_core_input_validation_fails() {
    let mut w = World::start(false).await;
    let original = std::fs::read_to_string(&w.config).unwrap();
    freeze(&mut w);
    let radio = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let broker = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let socket = w.dir.path().join("api.sock");
    let mut config: zeesm::config::Config = toml::from_str(&original).unwrap();
    config.api.unix_socket = socket.clone();
    config.api.token_file = Some(w.dir.path().join("missing-token"));
    config.networks[0].transport = format!("tcp:{}", radio.local_addr().unwrap());
    write(&w, &config);
    rejected(&w, &radio, &broker).await;
    assert!(
        !socket.exists(),
        "failed preparation leaked the Unix socket"
    );
    let listener = tokio::net::TcpListener::bind(config.api.listen)
        .await
        .unwrap();
    drop(listener);
    let mut config: zeesm::config::Config = toml::from_str(&original).unwrap();
    config.api.unix_socket = socket.clone();
    write(&w, &config);
    w.restart().await;
    assert!(socket.exists());
    assert_eq!(w.get("/api/v1/health").await["process"], "ready");
}

#[cfg(all(unix, feature = "mqtt", feature = "ui"))]
#[tokio::test]
async fn startup_preparation_ignores_disabled_connector_inputs_and_does_not_contact_the_broker() {
    let mut w = World::start(false).await;
    let pipe = w.dir.path().join("disabled-input");
    fifo(&pipe);
    let broker = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut config: zeesm::config::Config =
        toml::from_str(&std::fs::read_to_string(&w.config).unwrap()).unwrap();
    config.ui.enabled = false;
    config.ui.assets_dir = pipe.clone();
    config.mqtt.enabled = false;
    config.mqtt.password_file = Some(pipe.clone());
    config.mqtt.username = Some("unused".into());
    config.mqtt.tls = Some(zeesm::config::BrokerTls {
        ca_file: pipe,
        client_identity: None,
    });
    config.mqtt.broker = broker.local_addr().unwrap().to_string();
    write(&w, &config);
    w.restart().await;
    assert!(
        tokio::time::timeout(Wait::from_millis(100), broker.accept())
            .await
            .is_err()
    );
    assert_eq!(w.client.get(&w.url).send().await.unwrap().status(), 404);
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
}
