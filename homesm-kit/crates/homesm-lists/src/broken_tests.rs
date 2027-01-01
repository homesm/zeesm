//! Broken input never ends the program: texts people share and the files
//! that say what may be installed, damaged (`homesm-base/src/broken.rs`).

#![allow(clippy::unwrap_used)]

use crate::{Catalogue, Channel, ChannelName, Range, Sources, Version, share};

#[path = "../../homesm-base/src/broken.rs"]
mod broken;

#[test]
fn shared_texts() {
    let seeds = [
        "a: 1\n# at 192.168.1.20 and 8.8.8.8\nkey: Ab3dEf7hIj9kLm1nOp2q\n",
        "é fe80::1 aa:bb:cc:dd:ee:ff 0x00158d0001a2b3c4 ann.smith@example.org nas.home.arpa\n",
        "{\"access_token\": 12345, body: {'password': \"joker€\"}}\n/cm?user=admin&Password=joker",
        "body:\n  - Secret: s3cr3t # the device's\n",
    ];
    broken::text("a shared text", &seeds, 6_000, |t| {
        share::marks(t);
        share::lookalike(t);
        share::reserved_word(t);
        share::item_name(t);
        t.chars().any(share::hidden);
    });
}

/// The catalogue, with data items and with an app.
#[test]
fn catalogues() {
    let seeds = [
        include_str!("../../../contracts/examples/marketplace/home-sm.catalogue.json"),
        include_str!("../../../contracts/examples/marketplace/with-an-app.catalogue.json"),
    ];
    let now = 1_794_560_400;
    broken::json("a catalogue", &seeds, 400, |t| {
        let Ok(c) = Catalogue::read(t.as_bytes(), now) else {
            return;
        };
        let homesm: Version = "1.0.0".parse().unwrap();
        for i in &c.items {
            let _ = i.shown_author();
            let _ = i.shown_tested_with();
            let _ = i.files_are_its_releases("https://github.com");
            let _ = c.newest_for(i, &homesm);
        }
    });
}

#[test]
fn versions_and_ranges() {
    let seeds = ["1.12.0-beta.3+7", ">=1.2.0 <2.0.0", "18446744073709551615.0.0"];
    broken::text("a version", &seeds, 15_000, |t| {
        let version = t.parse::<Version>();
        let range = t.parse::<Range>();
        if let (Ok(v), Ok(r)) = (&version, &range) {
            let _ = r.matches(v);
        }
    });
}

/// A channel file, read as a home reads it.
#[test]
fn channels() {
    let seed = include_str!("../../../contracts/examples/updates/dev.channel.json");
    let from = Sources {
        files: &["https://github.com/homesm/homesm/releases/download/"],
    };
    broken::json("a channel", &[seed], 2_000, |t| {
        if let Ok(c) = Channel::read(t.as_bytes(), ChannelName::Dev, &from) {
            let _ = c.file_for("linux-x86_64");
        }
    });
    let urls = [
        "https://github.com/homesm/homesm/releases/download/v1.0.0/homesm-1.0.0-linux-x86_64.tar.gz",
        "https://github.com/homesm/homesm/releases/download/..%2f%2E%2e/é/x",
    ];
    broken::text("an address", &urls, 6_000, |t| {
        let _ = from.takes_file(t);
    });
}
