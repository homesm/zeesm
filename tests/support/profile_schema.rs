use super::*;

#[tokio::test]
async fn schema_compilation_rejects_invalid_sources_without_disturbing_active_catalog() {
    let mut w = World::start(false).await;
    let identities = w.component().await;
    let source_dir = w.dir.path().join("sources");
    std::fs::create_dir(&source_dir).unwrap();
    let switch = include_str!("../../profiles/standard-on-off.toml");
    let temperature = include_str!("../../profiles/standard-temperature.toml");
    let source = source_dir.join("switch.toml");
    std::fs::write(&source, switch).unwrap();
    std::fs::write(source_dir.join("temperature.toml"), temperature).unwrap();
    let catalog = w.dir.path().join("catalog.cbor");
    let compile = || {
        Command::new(env!("CARGO_BIN_EXE_zeesm"))
            .args(["catalog-compile", "--source"])
            .arg(&source_dir)
            .arg("--output")
            .arg(&catalog)
            .output()
            .unwrap()
    };
    assert!(compile().status.success());
    let original = std::fs::read(&catalog).unwrap();
    let config = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(
        &w.config,
        format!(
            "development_catalog={:?}\n{config}",
            catalog.to_string_lossy()
        ),
    )
    .unwrap();
    w.restart().await;
    assert_eq!(w.component().await, identities);

    let invalid = [
        // Structural rules are exercised through the shipping compiler CLI.
        (format!("unknown=\"PRIVATE_UNTRUSTED_VALUE\"\n{switch}"), true),
        (switch.replace("schema_version = 1", "schema_version = 2"), true),
        (switch.replace("runtime_api = 1", "runtime_api = 2"), true),
        (switch.replace("endpoint = 1", "endpoint = 241"), true),
        (switch.replace("input_clusters = [6]", "input_clusters = []"), true),
        (switch.replace("input_clusters = [6]", "input_clusters = [6,6]"), true),
        (switch.replace("input_clusters = [6]", "input_clusters = [65536]"), true),
        (switch.replace("input_clusters = [6]", "input_clusters = [true]"), true),
        (format!("{switch}\nnumerator=1\n"), true),
        (format!("{switch}\nnumerator=1\ndenominator=0\n"), true),
        (format!("{switch}\nnumerator=1\ndenominator=\"2\"\n"), true),
        (switch.replace("endpoint = 1\ninput_clusters", "firmware=\"1.0\"\nfirmware_range={parser=\"dotted_u32\",minimum=[1],maximum=[2]}\nendpoint = 1\ninput_clusters"), true),
        // Relationships and UTF-8 byte limits remain semantic checks after schema validation.
        (switch.replace("primitive = \"zcl.on_off\"", "primitive = \"zcl.absent\""), false),
        (switch.replace("component = \"output\"", "component = \"missing\""), false),
        (switch.replace("vendor = \"Zigbee standard\"", &format!("vendor = {:?}", "é".repeat(300))), false),
    ];
    for (index, (candidate, schema_error)) in invalid.iter().enumerate() {
        assert_ne!(candidate, switch, "fixture {index} must change source");
        std::fs::write(&source, candidate).unwrap();
        let output = compile();
        assert!(!output.status.success(), "invalid fixture {index} compiled");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("invalid profile source"), "{stderr}");
        if *schema_error {
            assert!(stderr.contains("profile schema violation at"), "{stderr}");
        }
        assert!(!stderr.contains("PRIVATE_UNTRUSTED_VALUE"));
        assert_eq!(std::fs::read(&catalog).unwrap(), original);
    }
    // Rejected authoring work cannot change live control or the next startup.
    assert_eq!(
        execute(&w, "component", &identities.1, "switch.toggle", json!({})).await["status"],
        "succeeded"
    );
    w.restart().await;
    assert_eq!(w.component().await, identities);
    std::fs::write(&source, switch).unwrap();
    assert!(compile().status.success());
    assert_eq!(std::fs::read(&catalog).unwrap(), original);
}

#[tokio::test]
async fn schema_compiles_every_builtin_and_preserves_report_and_control_contracts() {
    let mut w = World::start_extra(
        false,
        0,
        2,
        0,
        false,
        &["--standard-capabilities", "--color-capabilities", "25"],
    )
    .await;
    let before = w.get("/api/v1/resources").await;
    let catalog = w.dir.path().join("catalog.cbor");
    let output = Command::new(env!("CARGO_BIN_EXE_zeesm"))
        .args(["catalog-compile", "--source"])
        .arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("profiles"))
        .arg("--output")
        .arg(&catalog)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let config = std::fs::read_to_string(&w.config).unwrap();
    std::fs::write(
        &w.config,
        format!(
            "development_catalog={:?}\n{config}",
            catalog.to_string_lossy()
        ),
    )
    .unwrap();
    w.restart().await;
    let after = w.get("/api/v1/resources").await;
    for previous in before["items"].as_array().unwrap() {
        let current = after["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == previous["id"])
            .unwrap();
        let by_id = |resource: &Value| {
            resource["components"]
                .as_array()
                .unwrap()
                .iter()
                .map(|c| (c["id"].as_str().unwrap().to_owned(), c.clone()))
                .collect::<std::collections::BTreeMap<_, _>>()
        };
        assert_eq!(by_id(current), by_id(previous));
        assert_eq!(current["profile_id"], previous["profile_id"]);
    }
    assert_eq!(
        w.get("/api/v1/profiles").await["items"]
            .as_array()
            .unwrap()
            .len(),
        zeesm::profiles::Catalog::builtin().len()
    );
    let component = after["items"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|r| r["components"].as_array().unwrap())
        .find(|c| {
            c["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .any(|cap| cap["id"] == "zeesm.switch")
        })
        .unwrap()["id"]
        .as_str()
        .unwrap();
    assert_eq!(
        execute(&w, "component", component, "switch.toggle", json!({})).await["status"],
        "succeeded"
    );
}
