use super::*;
use std::fs;

fn release(version: &str) -> Release {
    Release {
        version: version.into(),
        build: "0123456789abcdef0123456789abcdef01234567".into(),
    }
}
/// A data directory with a database of `schema` and a configuration that names it.
struct Gateway {
    directory: tempfile::TempDir,
    configuration: PathBuf,
}
impl Gateway {
    fn new(schema: i64) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let gateway = Self {
            configuration: directory.path().join("zeesm.toml"),
            directory,
        };
        fs::create_dir(gateway.data()).unwrap();
        gateway.configure("");
        gateway.schema(schema);
        gateway
    }
    fn data(&self) -> PathBuf {
        self.directory.path().join("data")
    }
    fn configure(&self, more: &str) {
        let text = format!(
            "schema_version = 1\ndata_dir = {}\n{more}\n[api]\nunix_socket = \"\"\nlisten = \"127.0.0.1:18080\"\n",
            toml::Value::String(self.data().display().to_string())
        );
        fs::write(&self.configuration, text).unwrap();
    }
    fn schema(&self, version: i64) {
        rusqlite::Connection::open(self.data().join(DATABASE))
            .unwrap()
            .pragma_update(None, "user_version", version)
            .unwrap();
    }
    fn place(&self, release: &Release) {
        let program = version_folder(&self.data(), release).unwrap().join(PROGRAM);
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        fs::write(program, "program").unwrap();
    }
    /// The record after an update from this program to `version`, with its saved data.
    fn updated_to(&self, version: &str) -> Release {
        let release = release(version);
        self.place(&release);
        save(&self.data(), &self.configuration, &release).unwrap();
        let record = Record {
            installed: Some(release.clone()),
            previous: Some(Previous {
                release: None,
                version: env!("CARGO_PKG_VERSION").into(),
                storage_schema: crate::storage::SCHEMA,
            }),
            last: Some(Last::installed(&release)),
            ..Record::default()
        };
        write(&self.data(), &record).unwrap();
        release
    }
    fn names(&self, directory: &str) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.data().join(directory))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

#[test]
fn a_record_is_read_whatever_a_later_version_added_and_refused_when_it_is_damaged() {
    let gateway = Gateway::new(1);
    let data = gateway.data();
    assert_eq!(read(&data).unwrap(), Record::default());
    gateway.updated_to("99.0.0");
    let path = folder(&data).join(FILE);
    let mut text: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    text["something_new"] = serde_json::json!({"level": 3});
    text["installed"]["size"] = serde_json::json!(5);
    fs::write(&path, text.to_string()).unwrap();
    assert_eq!(
        read(&data).unwrap().installed.unwrap().version,
        "99.0.0".to_owned()
    );
    fs::write(&path, "{").unwrap();
    assert!(newer(&data).is_err());
}

#[test]
fn a_newer_version_runs_until_the_installed_program_is_newer_or_its_files_are_gone() {
    let gateway = Gateway::new(1);
    let data = gateway.data();
    assert_eq!(newer(&data).unwrap(), None);
    assert!(!folder(&data).exists(), "nothing to remember");

    let latest = gateway.updated_to("99.0.0");
    assert_eq!(newer(&data).unwrap(), Some(latest.clone()));
    fs::remove_file(version_folder(&data, &latest).unwrap().join(PROGRAM)).unwrap();
    assert_eq!(newer(&data).unwrap(), None);

    gateway.updated_to("0.0.1");
    let mut record = read(&data).unwrap();
    record.channel = ChannelName::Beta;
    write(&data, &record).unwrap();
    // While a gateway runs on this data, its version's files stay.
    let running = crate::data_directory::lock(&data).unwrap();
    assert!(newer(&data).is_err());
    assert_eq!(gateway.names(VERSIONS).len(), 1);
    drop(running);
    assert_eq!(newer(&data).unwrap(), None);
    let record = read(&data).unwrap();
    assert_eq!(
        (record.channel, record.installed, record.previous),
        (ChannelName::Beta, None, None)
    );
    assert!(gateway.names(VERSIONS).is_empty());
    assert_eq!(gateway.names(DIRECTORY), [FILE]);
}

#[test]
fn a_record_names_only_folders_of_the_data_directory() {
    for (version, build) in [
        ("../../etc", "0123456"),
        ("1.0.0/..", "0123456"),
        ("..", "0123456"),
        ("", "0123456"),
        ("1.0.0", ""),
        ("1.0.0", "../012"),
        ("1.0.0", "a\\b"),
    ] {
        let release = Release {
            version: version.into(),
            build: build.into(),
        };
        assert!(release.directory().is_err(), "{version} {build}");
    }
    assert_eq!(
        release("1.2.0-beta.3").directory().unwrap(),
        "1.2.0-beta.3-0123456789ab"
    );
}

#[test]
fn a_sweep_keeps_the_version_that_runs_the_one_before_it_and_the_data_from_before() {
    let gateway = Gateway::new(1);
    let data = gateway.data();
    let (first, second) = (release("97.0.0"), release("98.0.0"));
    for version in [&first, &second] {
        gateway.place(version);
        save(&data, &gateway.configuration, version).unwrap();
    }
    let latest = gateway.updated_to("99.0.0");
    fs::write(download(&data), "part").unwrap();
    let mut record = read(&data).unwrap();
    record.previous.as_mut().unwrap().release = Some(second.clone());
    sweep(&data, &record).unwrap();
    assert_eq!(
        gateway.names(VERSIONS),
        [second.directory().unwrap(), latest.directory().unwrap()]
    );
    assert_eq!(
        gateway.names(DIRECTORY),
        [
            format!("{BEFORE}{}", latest.directory().unwrap()),
            FILE.into()
        ]
    );
}

#[test]
fn a_version_that_cannot_be_started_is_forgotten_and_the_reason_kept() {
    let gateway = Gateway::new(1);
    let data = gateway.data();
    let latest = gateway.updated_to("99.0.0");
    not_started(&data, &latest, &std::io::Error::other("no such loader")).unwrap();
    let record = read(&data).unwrap();
    let last = record.last.unwrap();
    assert_eq!((record.installed, record.previous), (None, None));
    assert_eq!(last.outcome, Outcome::Failed);
    assert_eq!(last.reason.as_deref(), Some("not_started"));
    assert_eq!(last.detail.as_deref(), Some("no such loader"));
    assert!(gateway.names(VERSIONS).is_empty());
}

#[test]
fn going_back_keeps_what_was_stored_since_unless_the_earlier_version_cannot_use_it() {
    let ours = crate::storage::SCHEMA;
    // What the newer version changed: the database's format, the configuration, or neither.
    for (schema, setting, restored) in [
        (ours, "", false),
        (ours + 1, "", true),
        (ours, "a_setting_this_version_does_not_know = 3", true),
    ] {
        let gateway = Gateway::new(ours);
        let data = gateway.data();
        gateway.updated_to("99.0.0");
        let before = fs::read(&gateway.configuration).unwrap();
        gateway.schema(schema);
        gateway.configure(setting);

        let running = crate::data_directory::lock(&data).unwrap();
        let refused = rollback(&gateway.configuration).unwrap_err();
        assert!(format!("{refused:#}").contains("stop it first"));
        drop(running);

        let returned = rollback(&gateway.configuration).unwrap();
        assert_eq!(returned.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(returned.data_restored, restored, "{schema} {setting}");
        assert_eq!(super::schema(&data).unwrap(), Some(ours));
        assert_eq!(fs::read(&gateway.configuration).unwrap(), before);
        assert_eq!(newer(&data).unwrap(), None);
        assert!(gateway.names(VERSIONS).is_empty());
        assert_eq!(gateway.names(DIRECTORY), [FILE]);
        let again = rollback(&gateway.configuration).unwrap_err();
        assert_eq!(again.to_string(), "no earlier version is kept");
    }
}

#[cfg(unix)]
#[test]
fn files_of_a_rollback_are_private_and_no_link_is_followed() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    let gateway = Gateway::new(crate::storage::SCHEMA);
    let data = gateway.data();
    let latest = gateway.updated_to("99.0.0");
    let saved = before(&data, &latest).unwrap();
    assert_eq!(fs::metadata(&saved).unwrap().mode() & 0o777, 0o700);
    gateway.schema(crate::storage::SCHEMA + 1);
    // A link where the command writes its copy is replaced, and its target is left alone.
    let outside = gateway.directory.path().join("outside");
    fs::write(&outside, "untouched").unwrap();
    symlink(&outside, data.join(format!("{DATABASE}.rollback"))).unwrap();
    symlink(&outside, folder(&data).join(format!("{FILE}.new"))).unwrap();
    assert!(rollback(&gateway.configuration).unwrap().data_restored);
    assert_eq!(fs::read_to_string(&outside).unwrap(), "untouched");
    for file in [data.join(DATABASE), folder(&data).join(FILE)] {
        let mode = fs::symlink_metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode, 0o100_600, "{}", file.display());
    }
}
