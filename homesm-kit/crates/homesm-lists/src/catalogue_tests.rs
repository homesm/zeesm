//! The catalogue's tests, with the examples of `contracts/examples/marketplace/`: files as a
//! home fetches them, one with data items and one with an app.

use serde_json::{Value, json};

use crate::{
    CATALOGUE_MAX_BYTES, Catalogue, ISSUED_AHEAD_MAX_SECONDS, ItemKind, Level, Refused, Version, is_item_id,
    is_label_name, is_login, reads_as_reserved,
};

const PLAIN: &str = include_str!("../../../contracts/examples/marketplace/home-sm.catalogue.json");
const CHANNEL: &str = include_str!("../../../contracts/examples/updates/dev.channel.json");

const DAY: u64 = 86_400;
/// The example was made at 2026-11-13 09:00 UTC.
const ISSUED: u64 = 1_794_560_400;
const NOW: u64 = ISSUED + 3600;

fn version(text: &str) -> Version {
    text.parse().unwrap()
}

fn example() -> Value {
    serde_json::from_str(PLAIN).unwrap()
}

fn read(document: &Value) -> Result<Catalogue, Refused> {
    Catalogue::read(document.to_string().as_bytes(), NOW)
}

#[test]
fn the_example_is_read_and_written_back_the_same() {
    let catalogue = Catalogue::read(PLAIN.as_bytes(), NOW).unwrap();
    assert_eq!(serde_json::to_value(&catalogue).unwrap(), example());
    assert_eq!(catalogue.issued, ISSUED);
    assert_eq!(catalogue.items.len(), 2);
    let plug = catalogue.item("homesm.tasmota_plug_http").unwrap();
    assert_eq!(plug.level, Level::Official);
    assert_eq!(plug.manifest.item, ItemKind::DeviceDescriptions);
    assert_eq!(plug.manifest.version, version("1.0.1"));
    assert_eq!(plug.shown_tested_with(), ["Sonoff S31 with Tasmota 14.2.0"]);
    let recipe = catalogue.item("octo-cat.motion_light").unwrap();
    assert_eq!(recipe.level, Level::Community);
    assert_eq!(recipe.manifest.item, ItemKind::Recipe);
    assert_eq!(recipe.shown_author(), Some(("octo-cat", Some("octo-cat"))));
    assert_eq!(recipe.author.as_ref().unwrap().id, Some(583_231));
    assert!(catalogue.item("nobody.nothing").is_none());
    let withdrawn = catalogue
        .withdrawal("octo-cat.motion_light", &version("1.0.1"))
        .unwrap();
    assert!(withdrawn.reason.as_deref().unwrap().contains("still in the room"));
    assert!(
        catalogue
            .withdrawal("octo-cat.motion_light", &version("1.0.2"))
            .is_none()
    );
}

#[test]
fn a_file_that_is_no_catalogue_is_refused() {
    // It names no kind, or another one.
    assert_eq!(
        Catalogue::read(br#"{"payload": "e30"}"#, NOW),
        Err(Refused::Kind { found: String::new() })
    );
    let refused = Catalogue::read(CHANNEL.as_bytes(), NOW).unwrap_err();
    assert_eq!(
        refused,
        Refused::Kind {
            found: "channel".into()
        }
    );
    assert_eq!(refused.code(), "kind");
    for file in ["", "not a file", "[1, 2]"] {
        assert_eq!(
            Catalogue::read(file.as_bytes(), NOW).unwrap_err().code(),
            "malformed",
            "{file}"
        );
    }
    let big = " ".repeat(CATALOGUE_MAX_BYTES + 1);
    assert_eq!(
        Catalogue::read(big.as_bytes(), NOW),
        Err(Refused::TooLarge {
            limit: CATALOGUE_MAX_BYTES
        })
    );
}

#[test]
fn a_catalogue_dated_more_than_a_day_ahead_is_refused_and_an_old_one_is_read() {
    let at = |now| Catalogue::read(PLAIN.as_bytes(), now);
    // Read at any time after it was made: nothing ends a catalogue.
    for now in [ISSUED, NOW, ISSUED + 400 * DAY, u64::MAX] {
        assert!(at(now).is_ok(), "{now}");
    }
    // A machine whose clock is a little behind still reads it.
    assert!(at(ISSUED - ISSUED_AHEAD_MAX_SECONDS).is_ok());
    let refused = at(ISSUED - ISSUED_AHEAD_MAX_SECONDS - 1).unwrap_err();
    assert_eq!(refused, Refused::Ahead { issued: ISSUED });
    assert_eq!(refused.code(), "ahead");
    // One dated years ahead, which would shut out every later one were it compared with them.
    let mut ahead = example();
    ahead["issued"] = json!(NOW + 3650 * DAY);
    assert_eq!(read(&ahead).unwrap_err().code(), "ahead");
    let mut none = example();
    none.as_object_mut().unwrap().remove("issued");
    assert_eq!(read(&none).unwrap_err().code(), "document");
}

#[test]
fn a_catalogue_that_breaks_its_rules_is_refused() {
    assert!(read(&example()).is_ok());
    type Change = fn(&mut Value);
    let cases: [(&str, Change); 9] = [
        ("the first version is not the manifest's", |c| {
            c["items"][0]["versions"][0]["version"] = json!("1.2.0");
        }),
        ("an item listed twice", |c| {
            c["items"][1]["manifest"]["id"] = json!("homesm.tasmota_plug_http");
        }),
        ("an http address", |c| {
            c["items"][1]["versions"][0]["url"] = json!("http://x");
        }),
        ("a file of no length", |c| {
            c["items"][1]["versions"][0]["size"] = json!(0);
        }),
        ("no versions", |c| {
            c["items"][1]["versions"] = json!([]);
        }),
        ("a manifest without its licence", |c| {
            c["items"][0]["manifest"]
                .as_object_mut()
                .unwrap()
                .remove("licence");
        }),
        ("an id that is not one", |c| {
            c["items"][0]["manifest"]["id"] = json!("Motion Light");
        }),
        ("a withdrawal of no item", |c| {
            c["withdrawn"][0]["id"] = json!("nothing");
        }),
        ("no list of withdrawn versions", |c| {
            c.as_object_mut().unwrap().remove("withdrawn");
        }),
    ];
    for (what, change) in cases {
        let mut changed = example();
        change(&mut changed);
        assert_eq!(read(&changed).unwrap_err().code(), "document", "{what}");
    }
    // What this version does not know is kept for the caller to pass over: a kind, a level,
    // a member of a later catalogue.
    let mut newer = example();
    newer["items"][0]["manifest"]["item"] = json!("soundscape");
    newer["items"][1]["level"] = json!("sponsored");
    newer["items"][1]["added_later"] = json!([1, 2]);
    let catalogue = read(&newer).unwrap();
    assert_eq!(catalogue.items[0].manifest.item, ItemKind::Unknown);
    assert_eq!(catalogue.items[1].level, Level::Unknown);
}

#[test]
fn the_newest_version_for_a_home_works_with_its_homesm_and_was_not_withdrawn() {
    let mut document = example();
    let item = &mut document["items"][1];
    item["manifest"]["homesm"] = json!(">=0.5.0");
    item["versions"][0]["homesm"] = json!(">=0.5.0");
    let mut older = item["versions"][0].clone();
    older["version"] = json!("1.0.0");
    older["homesm"] = json!(">=0.1.0");
    item["versions"].as_array_mut().unwrap().push(older);
    let mut catalogue = read(&document).unwrap();
    let item = catalogue.item("octo-cat.motion_light").unwrap().clone();
    // 1.0.2 needs homesm 0.5.0 or later; 1.0.0 works with 0.1.0.
    let newest =
        |c: &Catalogue, homesm: &str| c.newest_for(&item, &version(homesm)).map(|v| v.version.clone());
    assert_eq!(newest(&catalogue, "0.5.0"), Some(version("1.0.2")));
    assert_eq!(newest(&catalogue, "0.1.0"), Some(version("1.0.0")));
    assert_eq!(newest(&catalogue, "0.0.1"), None);
    // A withdrawn version is not offered, though the item lists it.
    catalogue.withdrawn[0].version = version("1.0.2");
    assert_eq!(newest(&catalogue, "0.5.0"), Some(version("1.0.0")));
}

#[test]
fn an_id_holds_a_github_login_in_lower_case() {
    for id in [
        "homesm.motion_light",
        "octo-cat.shelly_plug",
        "a.b",
        "0day.plug",
        "a-very-long-login-of-thirty-nine-chars-.item",
        "under_score.item_2",
    ] {
        assert!(is_item_id(id), "{id}");
    }
    for id in [
        "",
        "nodot",
        "Octo-Cat.plug",
        "-cat.plug",
        "octo.cat.plug",
        "octo-cat.Plug",
        "octo-cat.9plug",
        "octo-cat.",
        ".plug",
        "a-login-that-is-longer-than-thirty-nine-x.item",
        "octo cat.plug",
    ] {
        assert!(!is_item_id(id), "{id}");
    }
}

#[test]
fn a_brand_beside_the_programs_own_does_not_read_as_the_projects() {
    // Ordinary makers and models, and phrases that only hold the letters.
    for brand in [
        "Shelly Plug S",
        "Shelly Plug S (Gen 2)",
        "M\u{fc}ller Licht LED",
        "Smart home smoke detector",
        "sm light strip",
        "The latest edition",
        "Home SM 3",
        "Acme Untested-9",
    ] {
        assert!(!reads_as_reserved(brand), "{brand}");
    }
    for brand in [
        // A word as a whole word; the project's names inside a longer word too.
        "HomeSM Official Verified plug",
        "Plug (official)",
        "well-tested plug",
        "HomeSMplug",
        "my-home-sm plug",
        "home.sm strip",
        // Letters that read as others, and a Latin letter with a mark in a word's place.
        "0fficial plug",
        "horne-sm plug",
        "H\u{f6}meSM plug",
        "Verifi\u{e9}d plug",
        // What cannot be judged: a letter of another alphabet, a dotless i,
        // a direction mark, a line break.
        "H\u{43e}meSM",
        "Off\u{131}c\u{131}al plug",
        "plug\u{202e}",
        "plug\nx",
    ] {
        assert!(reads_as_reserved(brand), "{brand:?}");
    }
}

#[test]
fn a_label_shows_only_a_name_that_cannot_pass_for_another() {
    for name in ["octo-cat", "Anna Example", "j.doe_2", "x"] {
        assert!(is_label_name(name), "{name}");
    }
    for name in [
        "",
        "HomeSM",
        "home-sm",
        "Home SM team",
        "home.sm",
        "the Official one",
        "verified-anna",
        "tested",
        "Certified Installer",
        // A Cyrillic letter in place of a Latin one, a direction mark, a line break.
        "H\u{043e}meSM",
        "anna\u{202e}",
        "anna\nOfficial",
        " anna",
        "anna · Official",
        "a-name-that-is-longer-than-forty-characters-x",
    ] {
        assert!(!is_label_name(name), "{name:?}");
    }
    // A letter that reads as another is taken as that other: a small L or a
    // one for a capital I, a zero for an o, rn for m.
    for name in [
        "CERTlFIED",
        "CERT1FIED",
        "0fficial-x",
        "verlfied-anna",
        "horne-sm",
        "certlfied",
    ] {
        assert!(!is_label_name(name), "{name:?}");
    }
    // A login is one word: the letters of a reserved word anywhere in it.
    for name in ["homesmith", "contested-99"] {
        assert!(!is_label_name(name), "{name:?}");
    }
    for login in ["octo-cat", "a", "A1", "x-y-z"] {
        assert!(is_login(login), "{login}");
    }
    for login in [
        "",
        "-a",
        "a-",
        "a--b",
        "a_b",
        "a.b",
        "a b",
        "a-login-that-is-longer-than-thirty-nine-x",
    ] {
        assert!(!is_login(login), "{login}");
    }
}

#[test]
fn a_community_item_is_named_by_what_a_label_may_show() {
    let author = |author: Value| {
        let mut document = example();
        document["items"][1]["author"] = author;
        let catalogue = read(&document).unwrap();
        catalogue.items[1]
            .shown_author()
            .map(|(name, login)| (name.to_owned(), login.map(str::to_owned)))
    };
    assert_eq!(
        author(json!({ "name": "Anna Example", "login": "anna-e", "id": 7 })),
        Some(("Anna Example".into(), Some("anna-e".into())))
    );
    // A shown name that a label may not show gives way to the login.
    assert_eq!(
        author(json!({ "name": "HomeSM", "login": "anna-e", "id": 7 })),
        Some(("anna-e".into(), Some("anna-e".into())))
    );
    // Neither may be shown: the item has no name for a label.
    assert_eq!(
        author(json!({ "name": "Official", "login": "homesm-team", "id": 7 })),
        None
    );
    assert_eq!(author(json!({ "name": "Official" })), None);
    // No author at all.
    let mut document = example();
    document["items"][1].as_object_mut().unwrap().remove("author");
    assert_eq!(read(&document).unwrap().items[1].shown_author(), None);
    // What an item was tried on is cut to what a page shows.
    let mut document = example();
    document["items"][0]["tested_with"] =
        json!(["x".repeat(300), "", "a\u{0007}b", "4", "5", "6", "7", "8", "9"]);
    let shown = read(&document).unwrap().items[0].shown_tested_with();
    assert_eq!(shown.len(), 7);
    assert_eq!(shown[0].len(), 100);
    assert_eq!(shown[1], "ab");
}

const WITH_APP: &str = include_str!("../../../contracts/examples/marketplace/with-an-app.catalogue.json");

#[test]
fn an_app_carries_its_repository_and_a_block_names_an_item_or_a_repository() {
    let document: Value = serde_json::from_str(WITH_APP).unwrap();
    let catalogue = read(&document).unwrap();
    // Written and read again, it is the same.
    assert_eq!(
        read(&serde_json::to_value(&catalogue).unwrap()).unwrap(),
        catalogue
    );
    let app = catalogue.item("octo-cat.desk_plug").unwrap();
    let repository = app.repository.as_ref().unwrap();
    assert_eq!(
        (repository.name.as_str(), repository.owner),
        ("octo-cat/desk-plug", 583_231)
    );
    assert!(matches!(
        &app.manifest.module.as_ref().unwrap().runs,
        crate::Runs::Program { program } if program == "bin/desk-plug"
    ));
    assert!(catalogue.block("example-bad.lamp", None).is_some());
    assert!(catalogue.block("other.lamp", Some("example-bad/lamp")).is_some());
    assert!(catalogue.block("other.lamp", Some("example-bad/other")).is_none());
    assert!(catalogue.block("octo-cat.desk_plug", None).is_none());
    let broken = |path: &str, value: Value| {
        let mut d = document.clone();
        *d.pointer_mut(path).unwrap() = value;
        read(&d).unwrap_err().code()
    };
    for name in [
        "Octo-Cat/x",
        "octo-cat",
        "octo-cat/",
        "octo-cat/..",
        "a/b/c",
        "octo-cat/a b",
    ] {
        assert_eq!(
            broken("/items/0/repository/name", json!(name)),
            "document",
            "{name}"
        );
        assert_eq!(broken("/blocked/0/repository", json!(name)), "document", "{name}");
    }
    assert_eq!(broken("/blocked/0/id", json!("no id")), "document");
    assert_eq!(broken("/blocked/0", json!({ "reason": "x" })), "document");
    assert_eq!(broken("/blocked/0/reason", json!("x".repeat(801))), "document");
}

#[test]
fn an_apps_files_are_the_releases_of_the_repository_it_names() {
    const GITHUB: &str = "https://github.com";
    let document: Value = serde_json::from_str(WITH_APP).unwrap();
    let ours = |change: &dyn Fn(&mut Value)| {
        let mut changed = document.clone();
        change(&mut changed["items"][0]);
        read(&changed).unwrap().items[0].files_are_its_releases(GITHUB)
    };
    assert!(ours(&|_| {}));
    let at = |url: &str| ours(&|app| app["versions"][0]["url"] = json!(url));
    assert!(at(
        "https://github.com/octo-cat/desk-plug/releases/download/v9.0.0/homesm-app.tar"
    ));
    for url in [
        // Another repository, an account with a similar name, a repository whose name begins so.
        "https://github.com/octo-cat/lamp/releases/download/v1.2.0/homesm-app.tar",
        "https://github.com/octo-cat-x/desk-plug/releases/download/v1.2.0/homesm-app.tar",
        "https://github.com/octo-cat/desk-plug-x/releases/download/v1.2.0/homesm-app.tar",
        // Not a release of it.
        "https://github.com/octo-cat/desk-plug/raw/main/homesm-app.tar",
        // Another host with the right path, also written as a user's name.
        "https://github.com.example.org/octo-cat/desk-plug/releases/download/v1.2.0/homesm-app.tar",
        "https://github.com@example.org/octo-cat/desk-plug/releases/download/v1.2.0/homesm-app.tar",
        "https://catalog.example.org/octo-cat/desk-plug/releases/download/v1.2.0/homesm-app.tar",
        // A way out of it, plain and escaped, and an address with a query.
        "https://github.com/octo-cat/desk-plug/releases/download/../../../lamp/homesm-app.tar",
        "https://github.com/octo-cat/desk-plug/releases/download/%2E%2e/x",
        "https://github.com/octo-cat/desk-plug/releases/download/v1.2.0/homesm-app.tar?to=x",
        "https://github.com/octo-cat/desk-plug/releases/download/",
    ] {
        assert!(!at(url), "{url}");
    }
    // One version from elsewhere is enough, and an app without a repository has no releases.
    assert!(!ours(&|app| {
        let mut older = app["versions"][0].clone();
        older["version"] = json!("1.1.0");
        older["url"] = json!("https://example.org/homesm-app.tar");
        app["versions"].as_array_mut().unwrap().push(older);
    }));
    assert!(!ours(&|app| {
        app.as_object_mut().unwrap().remove("repository");
    }));
}
