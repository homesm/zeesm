//! The tests of the channel documents, of the manifests a catalogue holds, and of which release
//! is newer. The files a reader must refuse are the contract's own
//! (`contracts/examples/updates/refused/`), which the release tool's tests read too, so that
//! the home and the tool refuse the same files with the same words.

use crate::{
    CHANGES_MAX_CHARS, CHANNEL_MAX_BYTES, Channel, ChannelName, Compared, Error, Installed, Manifest, Range,
    Runs, Sources, Version,
};

const DEV: &str = include_str!("../../../contracts/examples/updates/dev.channel.json");
const STABLE: &str = include_str!("../../../contracts/examples/updates/stable.channel.json");
const RELEASE: &str = include_str!("../../../contracts/examples/updates/0.1.0.release.json");

const DAY: u64 = 86_400;
/// The examples' times: the build was made, and reached dev, at 2026-11-13 09:00 UTC. The same
/// build reached stable 8 days later.
const RELEASED: u64 = 1_794_560_400;

/// Where a home takes HomeSM's releases from.
const HOME: Sources<'_> = Sources {
    files: &["https://github.com/homesm/homesm/releases/download/"],
};

fn version(text: &str) -> Version {
    text.parse().unwrap()
}

fn read(file: &str) -> Result<Channel, Error> {
    Channel::read(file.as_bytes(), ChannelName::Dev, &HOME)
}

/// The dev example with a file's address in place of the x86-64 one's.
fn with_url(url: &str) -> String {
    let changed = DEV.replace(
        "https://github.com/homesm/homesm/releases/download/v0.1.0/homesm-0.1.0-linux-x86_64.tar.gz",
        url,
    );
    assert_ne!(changed, DEV);
    changed
}

/// The same JSON with 32.0 written as 32: a number is the same number either way.
fn whole_numbers(value: serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Value::Number(n) => match n.as_f64() {
            Some(f) if n.is_f64() && f.fract() == 0.0 && f.abs() < 1e15 => Value::from(f as i64),
            _ => Value::Number(n),
        },
        Value::Array(items) => items.into_iter().map(whole_numbers).collect(),
        Value::Object(fields) => fields.into_iter().map(|(k, v)| (k, whole_numbers(v))).collect(),
        other => other,
    }
}

// ---- Reading a channel file --------------------------------------------------

#[test]
fn a_channel_file_is_read_as_it_is() {
    let channel = read(DEV).unwrap();
    assert_eq!(channel.channel, ChannelName::Dev);
    assert_eq!(channel.version, version("0.1.0"));
    assert_eq!(channel.build, "5728ccb");
    assert_eq!(
        (channel.made, channel.released, channel.issued),
        (RELEASED, RELEASED, RELEASED)
    );
    assert_eq!(
        channel.notes,
        "https://github.com/homesm/homesm/releases/tag/v0.1.0"
    );
    // What is new, in plain text, a point of a list on a line of its own.
    let changes = channel.changes.as_deref().unwrap();
    assert!(changes.lines().any(|l| l.starts_with("- ")), "{changes}");
    assert_eq!(channel.files.len(), 5);
    let file = channel.file_for("x86_64-linux-musl").unwrap();
    assert_eq!(
        file.url,
        "https://github.com/homesm/homesm/releases/download/v0.1.0/homesm-0.1.0-linux-x86_64.tar.gz"
    );
    assert_eq!(file.size, 34_393_702);
    assert_eq!(file.sha512.len(), 128);
    // An SMHUB takes the RISC-V archive, as a Linux machine on RISC-V does.
    assert!(
        channel
            .file_for("riscv64-linux-musl")
            .unwrap()
            .url
            .ends_with("homesm-0.1.0-linux-riscv64.tar.gz")
    );
    // The app HomeSM Server is a platform of its own.
    assert!(
        channel
            .file_for("android-app")
            .unwrap()
            .url
            .ends_with("homesm-server-0.1.0-android.apk")
    );
    assert!(channel.file_for("mips-linux-musl").is_none());
    // White space around the object is no part of it.
    assert_eq!(read(&format!("\n {DEV} \n")).unwrap(), channel);
}

#[test]
fn one_channel_is_never_taken_for_another() {
    let error = Channel::read(DEV.as_bytes(), ChannelName::Stable, &HOME).unwrap_err();
    assert_eq!(error, Error::Channel { found: "dev".into() });
    assert_eq!(error.code(), "channel");
    assert!(Channel::read(STABLE.as_bytes(), ChannelName::Stable, &HOME).is_ok());
}

#[test]
fn one_kind_is_never_taken_for_another() {
    // The release tool's own record is not something a home reads.
    assert_eq!(
        read(RELEASE),
        Err(Error::Kind {
            found: "release".into()
        })
    );
    // A document whose meaning changes takes a new kind, and this reader refuses it.
    let later = DEV.replace("\"kind\": \"channel\"", "\"kind\": \"channel-2\"");
    let error = read(&later).unwrap_err();
    assert_eq!(
        error,
        Error::Kind {
            found: "channel-2".into()
        }
    );
    assert_eq!(error.code(), "kind");
    // A file that names no kind, whatever else it holds.
    assert_eq!(read("{}"), Err(Error::Kind { found: String::new() }));
}

#[test]
fn a_file_over_the_size_is_refused_unread() {
    let limit = CHANNEL_MAX_BYTES;
    assert_eq!(limit, 128 * 1024);
    assert_eq!(read(&" ".repeat(limit + 1)), Err(Error::TooLarge { limit }));
    // One of exactly the size is read.
    let full = format!("{DEV}{}", " ".repeat(limit - DEV.len()));
    assert_eq!(full.len(), limit);
    assert!(read(&full).is_ok());
}

/// Every file of `contracts/examples/updates/refused/` is refused with the word its line of
/// `cases.tsv` names.
#[test]
fn every_refused_case_of_the_contract_is_refused_with_its_word() {
    let dir =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts/examples/updates/refused");
    let cases = std::fs::read_to_string(dir.join("cases.tsv")).unwrap();
    let mut words = std::collections::HashMap::<String, usize>::new();
    for line in cases.lines().filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let fields: Vec<&str> = line.split('\t').collect();
        let [file, channel, word] = fields[..] else {
            panic!("a line of cases.tsv has three fields: {line}");
        };
        let bytes = std::fs::read(dir.join(file)).unwrap();
        let read = Channel::read(&bytes, channel.parse().unwrap(), &HOME);
        assert_eq!(read.map(|_| ()).map_err(|e| e.code()), Err(word), "{file}");
        *words.entry(word.to_owned()).or_default() += 1;
    }
    // Cases of every word there is, most of them about where a file comes from.
    for word in ["too_large", "malformed", "kind", "channel", "document", "address"] {
        assert!(words.contains_key(word), "{word}");
    }
    assert!(words["address"] >= 20, "{words:?}");
}

#[test]
fn a_document_s_fields_are_held_to_its_schema() {
    let cases = [
        ("\"5728ccb\"", "\"not-hex\""),
        (
            "https://github.com/homesm/homesm/releases/tag/v0.1.0",
            "http://github.com/homesm/homesm/releases/tag/v0.1.0",
        ),
        (
            "https://github.com/homesm/homesm/releases/download/v0.1.0/homesm-0.1.0-linux-x86_64.tar.gz",
            "ftp://x/y",
        ),
        ("\"aarch64-linux-musl\"", "\"x86_64-linux-musl\""),
        ("\"0.1.0\"", "\"0.1\""),
        // Made after it was released; released after the document was written.
        ("\"made\": 1794560400", "\"made\": 1794560401"),
        ("\"released\": 1794560400", "\"released\": 1794560401"),
        // No time the build was made at.
        ("\"made\": 1794560400,", ""),
        ("\"size\": 13934817", "\"size\": 0"),
        // A SHA-256 where the SHA-512 belongs, upper-case digits, or another field's name.
        (
            "116b4c3d006f496f972cdc7151c51146c731e1d7ea77f558b1ca4ccf6965ac930f428a994770e3483d06f9156f47172253bfca0f25c277e6ace594fe022c884b",
            "e3e39cce1fd0f6b01a5002bf26add690090fb24de28026a7c30f5025f0457b00",
        ),
        ("116b4c3d006f496f", "116B4C3D006F496F"),
        ("\"sha512\"", "\"sha256\""),
    ];
    for (from, to) in cases {
        let changed = DEV.replace(from, to);
        assert_ne!(changed, DEV, "{from}");
        assert_eq!(read(&changed).unwrap_err().code(), "document", "{from} -> {to}");
    }
    // A field a newer release tool adds is passed over.
    assert!(read(&DEV.replacen('{', "{\"added_later\": [1, 2.5], ", 1)).is_ok());
}

#[test]
fn the_text_of_what_is_new_has_a_limit_and_may_be_left_out() {
    let with = |changes: Option<String>| {
        let mut channel = read(DEV).unwrap();
        channel.changes = changes;
        (serde_json::to_string(&channel).unwrap(), channel)
    };
    let (without, channel) = with(None);
    assert!(!without.contains("changes"));
    assert_eq!(read(&without), Ok(channel));
    // Its limit counts characters, not bytes.
    let (full, channel) = with(Some("\u{e9}".repeat(CHANGES_MAX_CHARS)));
    assert_eq!(read(&full), Ok(channel));
    for changes in [String::new(), "x".repeat(CHANGES_MAX_CHARS + 1)] {
        assert_eq!(read(&with(Some(changes)).0).unwrap_err().code(), "document");
    }
}

// ---- Where a release's files come from ----------------------------------------

#[test]
fn a_file_from_anywhere_but_the_one_repository_refuses_the_whole_document() {
    let file = "v0.1.0/homesm-0.1.0-linux-x86_64.tar.gz";
    for from in [
        // Another repository, and accounts and repositories whose names begin the same.
        "https://github.com/homesm/another/releases/download/",
        "https://github.com/homesm/homesm-x/releases/download/",
        "https://github.com/homesm-x/homesm/releases/download/",
        "https://github.com/x-homesm/homesm/releases/download/",
        // The repository, but no release of it.
        "https://github.com/homesm/homesm/raw/main/",
        "https://github.com/homesm/homesm/releases/downloads/",
        // Another host with the right path, one that begins the same, another port.
        "https://downloads.example.org/homesm/homesm/releases/download/",
        "https://github.com.example.org/homesm/homesm/releases/download/",
        "https://github.com:8443/homesm/homesm/releases/download/",
        "https://GitHub.com/homesm/homesm/releases/download/",
        // The host in the place of a user.
        "https://github.com@downloads.example.org/homesm/homesm/releases/download/",
        "https://github.com:443@downloads.example.org/homesm/homesm/releases/download/",
        // Steps up from the right place, plain and escaped.
        "https://github.com/homesm/homesm/releases/download/../../../../x/y/",
        "https://github.com/homesm/homesm/releases/download/%2e%2E/%2E%2e/",
        "https://github.com/homesm/homesm/releases/download/..%2f..%2F/",
        "https://github.com/homesm/homesm/releases/download/..%5c..%5C/",
    ] {
        let url = format!("{from}{file}");
        let error = read(&with_url(&url)).unwrap_err();
        assert_eq!(error, Error::Address { found: url.clone() }, "{url}");
        assert_eq!(error.code(), "address");
        assert!(error.to_string().contains(&url));
    }
    // Without encryption no address is one, wherever it leads.
    for from in ["http", "HTTPS", "ftp"] {
        let url = format!("{from}://github.com/homesm/homesm/releases/download/{file}");
        assert_eq!(read(&with_url(&url)).unwrap_err().code(), "document", "{url}");
    }
    // The file of another machine than the reader's counts as well: one entry elsewhere, and
    // nothing of the document is used.
    let other = DEV.replace(
        "https://github.com/homesm/homesm/releases/download/v0.1.0/homesm-0.1.0-windows-x86_64.zip",
        "https://downloads.example.org/homesm-0.1.0-windows-x86_64.zip",
    );
    assert_eq!(read(&other).unwrap_err().code(), "address");
}

#[test]
fn a_reader_takes_files_from_each_place_it_names_and_from_no_other() {
    let from = |files: &'static [&'static str]| Sources { files };
    let two = from(&["https://one.example.org/a/", "https://two.example.org/"]);
    for url in [
        "https://one.example.org/a/x",
        "https://one.example.org/a/b/c..d/x-1.0.0+2.tar.gz",
        "https://two.example.org/x",
        "https://two.example.org/a%20b@c",
    ] {
        assert!(two.takes_file(url), "{url}");
    }
    for url in [
        "https://one.example.org/ab/x",
        "https://one.example.org/a",
        "https://one.example.org/a/",
        "https://one.example.org/a//x",
        "https://one.example.org/a/x/",
        "https://one.example.org/a/./x",
        "https://one.example.org/a/../x",
        "https://one.example.org/a/x\\..\\y",
        "https://one.example.org/a/x?y",
        "https://one.example.org/a/x#y",
        "https://two.example.org.example.net/x",
        "http://two.example.org/x",
        "",
    ] {
        assert!(!two.takes_file(url), "{url}");
    }
    // A beginning that ends inside a name, one without encryption and none at all take nothing.
    assert!(!from(&["https://github.com/homesm"]).takes_file("https://github.com/homesm-x/y"));
    assert!(!from(&["https://github.com/homesm"]).takes_file("https://github.com/homesm/y"));
    assert!(!from(&["http://one.example.org/"]).takes_file("http://one.example.org/x"));
    assert!(!from(&[""]).takes_file("https://one.example.org/x"));
    assert!(!from(&[]).takes_file("https://one.example.org/x"));
}

// ---- Documents -------------------------------------------------------------

#[test]
fn the_plain_examples_are_documents_and_are_written_back_the_same() {
    for text in [DEV, STABLE] {
        let channel: Channel = serde_json::from_str(text).unwrap();
        channel.check().unwrap();
        let written = serde_json::to_value(&channel).unwrap();
        assert_eq!(written, serde_json::from_str::<serde_json::Value>(text).unwrap());
        assert_eq!(written["kind"], "channel");
    }
    // Every channel points at the same files.
    let dev: Channel = serde_json::from_str(DEV).unwrap();
    let stable: Channel = serde_json::from_str(STABLE).unwrap();
    assert_eq!(dev.files, stable.files);
    assert_eq!(
        (dev.channel, stable.channel),
        (ChannelName::Dev, ChannelName::Stable)
    );
    // The build's own time is the same on every channel; the time it reached the channel is not.
    assert_eq!((dev.made, stable.made), (RELEASED, RELEASED));
    assert_eq!((dev.released, stable.released), (RELEASED, RELEASED + 8 * DAY));
}

#[test]
fn every_manifest_example_of_the_contract_is_read_and_written_back_the_same() {
    let examples = [
        include_str!("../../../contracts/examples/manifests/homesm-motion-light.manifest.json"),
        include_str!("../../../contracts/examples/manifests/homesm-online.manifest.json"),
        include_str!("../../../contracts/examples/manifests/homesm-smlight.manifest.json"),
        include_str!("../../../contracts/examples/manifests/homesm-wled.manifest.json"),
        include_str!("../../../contracts/examples/manifests/homesm-zigbee.manifest.json"),
        include_str!("../../../contracts/examples/manifests/ann-example-big-dial.manifest.json"),
    ];
    for text in examples {
        let manifest: Manifest = serde_json::from_str(text).unwrap();
        assert_eq!(manifest.format, 1);
        let written = serde_json::to_value(&manifest).unwrap();
        assert_eq!(
            whole_numbers(written),
            whole_numbers(serde_json::from_str(text).unwrap()),
            "{}",
            manifest.id
        );
    }
    let zigbee: Manifest = serde_json::from_str(examples[4]).unwrap();
    let module = zigbee.module.unwrap();
    assert!(matches!(module.runs, Runs::Program { ref program } if program == "bin/zeesm"));
    let wled: Manifest = serde_json::from_str(examples[3]).unwrap();
    assert!(matches!(wled.module.unwrap().runs, Runs::Role { ref role } if role == "wled"));
    // A way to run that a later HomeSM adds does not make the manifest unreadable.
    let later = examples[3].replace("\"role\"", "\"container\"");
    let manifest: Manifest = serde_json::from_str(&later).unwrap();
    assert!(matches!(manifest.module.unwrap().runs, Runs::Other(_)));
}

#[test]
fn a_downloaded_file_is_this_one_by_its_sha_512_and_length() {
    let channel: Channel = serde_json::from_str(DEV).unwrap();
    let file = channel.file_for("aarch64-linux-musl").unwrap();
    let mut sha512 = [0u8; 64];
    for (i, byte) in sha512.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&file.sha512[2 * i..2 * i + 2], 16).unwrap();
    }
    assert!(file.is(&sha512, file.size));
    assert!(!file.is(&sha512, file.size + 1));
    sha512[63] ^= 1;
    assert!(!file.is(&sha512, file.size));
}

// ---- Which release is newer --------------------------------------------------

#[test]
fn versions_are_ordered_by_semantic_versioning_s_precedence() {
    let ascending = [
        "0.1.0",
        "0.1.1",
        "0.2.0",
        "0.10.0",
        "1.0.0-alpha",
        "1.0.0-alpha.1",
        "1.0.0-alpha.beta",
        "1.0.0-beta",
        "1.0.0-beta.2",
        "1.0.0-beta.11",
        "1.0.0-rc.1",
        "1.0.0",
        "1.0.1",
        "2.0.0",
        "10.0.0",
    ];
    for (i, a) in ascending.iter().enumerate() {
        for (j, b) in ascending.iter().enumerate() {
            assert_eq!(version(a).cmp(&version(b)), i.cmp(&j), "{a} and {b}");
        }
    }
    assert_eq!(version("1.0.0-1"), version("1.0.0-01"));
    assert_eq!(version("1.4.0").to_string(), "1.4.0");
    for bad in [
        "",
        "1",
        "1.0",
        "1.0.0.0",
        "v1.0.0",
        "1.0.0-",
        "1.0.0+build",
        "1.0.x",
        "1. 0.0",
        "1.0.0-a_b",
        "1234567890.0.0",
    ] {
        assert!(bad.parse::<Version>().is_err(), "{bad}");
    }
    assert!("9".repeat(70).parse::<Version>().is_err());
}

#[test]
fn a_range_says_which_versions_of_homesm_an_item_works_with() {
    let range = |text: &str| text.parse::<Range>().unwrap();
    let cases = [
        (">=0.4.0 <2.0.0", "0.4.0", true),
        (">=0.4.0 <2.0.0", "1.9.9", true),
        (">=0.4.0 <2.0.0", "2.0.0", false),
        (">=0.4.0 <2.0.0", "0.3.9", false),
        (">=0.1.0", "0.1.0", true),
        (">=0.1.0", "5.0.0", true),
        (">0.1.0", "0.1.0", false),
        ("<=1.0.0", "1.0.0", true),
        ("<1.0.0", "1.0.0-rc.1", true),
        (">=1.0.0", "1.0.0-rc.1", false),
        ("1.2.3", "1.2.3", true),
        ("=1.2.3", "1.2.4", false),
        (">0.1.0 <=0.3.0", "0.3.0", true),
    ];
    for (text, v, inside) in cases {
        assert_eq!(range(text).matches(&version(v)), inside, "{text} and {v}");
    }
    assert_eq!(range(">=0.4.0 <2.0.0").to_string(), ">=0.4.0 <2.0.0");
    for bad in [
        "",
        ">=",
        "^1.0.0",
        ">=1.0",
        ">=1.0.0 =2.0.0",
        ">=1.0.0 2.0.0",
        ">=1.0.0  <2.0.0",
        ">=1.0.0 <2.0.0 <3.0.0",
        ">=1.0.0-rc.1",
    ] {
        assert!(bad.parse::<Range>().is_err(), "{bad}");
    }
}

#[test]
fn a_higher_version_number_is_newer_whatever_the_times() {
    let channel: Channel = serde_json::from_str(DEV).unwrap();
    let (older, newer) = (version("0.0.9"), version("0.1.1"));
    let me = |version, made| Installed {
        version,
        build: Some("abcdef0"),
        made,
    };
    assert_eq!(channel.compared_with(&me(&older, u64::MAX)), Compared::Newer);
    assert_eq!(channel.compared_with(&me(&newer, 0)), Compared::Older);
    // A release is newer than its own pre-releases.
    assert_eq!(
        channel.compared_with(&me(&version("0.1.0-rc.1"), u64::MAX)),
        Compared::Newer
    );
}

#[test]
fn the_numbers_of_our_releases_are_in_the_order_they_are_made() {
    // docs/development/ci.md, "The numbers": a home is offered what stands later in its channel.
    let on_dev = [
        "0.90.0-dev.1",
        "0.90.0-dev.2",
        "0.90.0-dev.10",
        // Merges after the first beta of 0.90.0, and after the release.
        "0.90.1-dev.1",
        "0.91.0-dev.1",
    ];
    let on_beta = [
        "0.90.0-beta.1",
        "0.90.0-beta.2",
        "0.90.0-beta.10",
        "0.90.0",
        "0.90.1-beta.1",
        "0.91.0-beta.1",
        "0.91.0",
    ];
    for channel in [&on_dev[..], &on_beta[..]] {
        for pair in channel.windows(2) {
            assert!(version(pair[0]) < version(pair[1]), "{} < {}", pair[0], pair[1]);
        }
    }
    // Whoever leaves dev for beta takes no beta made before that build, and the release after it.
    assert!(version("0.90.0-beta.2") < version("0.90.0-dev.1"));
    assert!(version("0.90.0-dev.1") < version("0.90.0"));
    assert!(version("0.90.0") < version("0.90.1-dev.1"));
}

#[test]
fn of_two_builds_of_one_version_the_one_made_later_is_newer() {
    let channel: Channel = serde_json::from_str(DEV).unwrap();
    let same = version("0.1.0");
    let me = |build, made| Installed {
        version: &same,
        build,
        made,
    };
    // The same commit is the same build, however it was shortened.
    assert_eq!(channel.compared_with(&me(Some("5728ccb"), 0)), Compared::Same);
    assert_eq!(
        channel.compared_with(&me(Some("5728ccb0123456789abcdef0123456789abcdef0"), 0)),
        Compared::Same
    );
    // Another build of the version, made before the channel's: every merge on dev.
    assert_eq!(
        channel.compared_with(&me(Some("1111111"), RELEASED - 1)),
        Compared::Newer
    );
    // Another build that is not older than the channel's: a developer's own, or a channel file
    // of an earlier build served again.
    assert_eq!(
        channel.compared_with(&me(Some("1111111"), RELEASED)),
        Compared::Older
    );
    assert_eq!(
        channel.compared_with(&me(Some("1111111"), RELEASED + 1)),
        Compared::Older
    );
    // A program that does not know its commit goes by the time alone.
    assert_eq!(channel.compared_with(&me(None, RELEASED - 1)), Compared::Newer);
    assert_eq!(channel.compared_with(&me(None, RELEASED + 1)), Compared::Older);
    // Too few digits name no commit.
    assert_eq!(
        channel.compared_with(&me(Some("5728"), RELEASED + 1)),
        Compared::Older
    );
}

#[test]
fn a_home_that_changes_its_channel_is_not_offered_an_earlier_build() {
    // The examples' build X was made on day 0 and reached stable on day 8. Another build of
    // the same version, Z, was made on day 3.
    let dev: Channel = serde_json::from_str(DEV).unwrap();
    let stable: Channel = serde_json::from_str(STABLE).unwrap();
    assert!(stable.released > RELEASED + 3 * DAY);
    let same = version("0.1.0");
    let me = |made| Installed {
        version: &same,
        build: Some("2222222"),
        made,
    };
    // A home that installed Z from the dev channel keeps Z's `made`. On stable it meets X,
    // which reached stable after Z was made and is still the earlier build.
    assert_eq!(stable.compared_with(&me(RELEASED + 3 * DAY)), Compared::Older);
    // A home that runs Z from its archive or image goes by Z's build time, a little before Z's
    // release was made.
    assert_eq!(
        stable.compared_with(&me(RELEASED + 3 * DAY - 600)),
        Compared::Older
    );
    // A home with a build made before X is offered X.
    assert_eq!(stable.compared_with(&me(RELEASED - DAY)), Compared::Newer);
    // The answer does not depend on the channel that offers the build, nor on when the build
    // reached it.
    for made in [0, RELEASED - 1, RELEASED, RELEASED + 1, stable.released, u64::MAX] {
        assert_eq!(
            stable.compared_with(&me(made)),
            dev.compared_with(&me(made)),
            "{made}"
        );
    }
    let later = Channel {
        released: stable.released + 30 * DAY,
        issued: stable.issued + 30 * DAY,
        ..stable.clone()
    };
    later.check().unwrap();
    assert_eq!(later.compared_with(&me(RELEASED + 3 * DAY)), Compared::Older);
}

#[test]
fn a_document_s_times_are_in_order() {
    let channel: Channel = serde_json::from_str(STABLE).unwrap();
    channel.check().unwrap();
    let with = |change: fn(&mut Channel)| {
        let mut changed = channel.clone();
        change(&mut changed);
        changed.check()
    };
    assert!(with(|c| c.made = c.released + 1).is_err());
    assert!(with(|c| c.released = c.issued + 1).is_err());
    // A document that is written again: the same build and release time.
    assert!(with(|c| c.issued += 180 * DAY).is_ok());
}
